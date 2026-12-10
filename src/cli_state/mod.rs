//! Ledger creation and the `mriya recover` command.
//!
//! `run` and `init` open a journal-backed ledger before provisioning, and
//! `recover` replays every journal left behind. Recovery never deletes a
//! retained volume: it verifies the volume is present and detached, prints the
//! configuration setting that would make it reusable, and removes the journal
//! only after cleanup verified its postconditions.

use std::{
    io::{self, Write},
    sync::Arc,
};

use mriya::{
    AllocationScope,
    AllocationTag,
    Backend,
    Cancellation,
    ClearOutcome,
    ConfigWriter,
    Disposition,
    JournalStore,
    LedgerSink,
    ResourceKind,
    ResourceLedger,
    ScalewayBackend,
    ScalewayConfig,
    Signal,
};

use crate::CliError;

mod recovery;

use recovery::{
    ReplayPermission,
    ownerless_journal_diagnostic,
    replay_permission,
    report_recovered,
};

/// Opens a journal-backed ledger for a new allocation.
///
/// # Errors
///
/// Returns [`CliError::Config`] when the state directory cannot be resolved.
pub(crate) fn open_ledger(scope: AllocationScope) -> Result<ResourceLedger, CliError> {
    let store = JournalStore::from_env(&mockable::DefaultEnv)
        .map_err(|error| CliError::Config(error.to_string()))?;
    Ok(open_ledger_with(&store, scope))
}

/// Opens a journal-backed ledger in an explicit store.
fn open_ledger_with(store: &JournalStore, scope: AllocationScope) -> ResourceLedger {
    let tag = AllocationTag::generate();
    let journal = store.handle(&tag);
    let sink: Arc<dyn LedgerSink> = Arc::new(journal);
    ResourceLedger::with_tag(scope, tag, Some(sink))
}

/// Warns on standard error when earlier runs left recovery journals behind.
pub(crate) fn warn_about_pending_journals() {
    let Ok(store) = JournalStore::from_env(&mockable::DefaultEnv) else {
        return;
    };
    let Ok(paths) = store.journals() else {
        return;
    };
    if paths.is_empty() {
        return;
    }
    warn_with(&store, &paths, &mut io::stderr());
}

/// Writes the pending-journal warning, if any journals remain.
fn warn_with(store: &JournalStore, paths: &[camino::Utf8PathBuf], target: &mut impl Write) {
    if paths.is_empty() {
        return;
    }
    writeln!(
        target,
        "warning: {} recovery journal(s) from earlier runs remain in {}; run `mriya recover` to clean them up",
        paths.len(),
        store.root()
    )
    .ok();
}

/// Replays every recovery journal and reports the outcome.
///
/// A journal whose owning `mriya run` is still alive is skipped: that run is
/// rewriting it and using the resources it names. A journal whose owner could
/// not be identified, as happens on a host without `/proc`, may belong to a
/// live run; it is kept unless the operator passed `force`, the explicit
/// assertion that no run owns it. The retained cache identifiers a recovery
/// preserves must already be recorded in configuration before the journal is
/// removed, so a journal that only carries the ID stays available to `mriya
/// recover` after the configuration is fixed.
///
/// # Parameters
///
/// - `cancellation`: signal view used to stop between journals and during cleanup.
/// - `force`: replay journals whose owning process could not be identified.
///
/// # Errors
///
/// Returns [`CliError`] when configuration, the journal directory, or the
/// backend cannot be used. Residual resources are reported as a failed result
/// rather than as a configuration error.
pub(crate) async fn recover_command(
    cancellation: &Cancellation,
    force: bool,
) -> Result<i32, CliError> {
    let store = JournalStore::from_env(&mockable::DefaultEnv)
        .map_err(|error| CliError::Config(error.to_string()))?;
    let paths = store
        .journals()
        .map_err(|error| CliError::Config(error.to_string()))?;

    let mut stdout = io::stdout();
    if paths.is_empty() {
        writeln!(stdout, "no recovery journals found in {}", store.root()).ok();
        return Ok(0);
    }

    let config = ScalewayConfig::load_without_cli_args()
        .map_err(|error| CliError::Config(error.to_string()))?;
    let backend = ScalewayBackend::new(config.clone())
        .map_err(|error| CliError::Backend(error.to_string()))?;
    let configured = configured_volume_id(&config);
    let recovery = Recovery {
        store: &store,
        backend: &backend,
        configured: configured.as_deref(),
        force,
    };

    let mut failed = false;
    for path in paths {
        if let Some(signal) = cancellation.signal() {
            writeln!(
                stdout,
                "{} received; stopped before replaying {path}",
                signal.as_str()
            )
            .ok();
            return Ok(signal.exit_code());
        }
        match recovery.replay_path(&path, cancellation, &mut stdout).await {
            ReplayStep::Settled | ReplayStep::Skipped => {}
            ReplayStep::Kept(reason) => {
                failed = true;
                writeln!(stdout, "journal kept at {path}: {reason}").ok();
            }
            ReplayStep::Interrupted(signal) => {
                writeln!(
                    stdout,
                    "{} received while replaying {path}; the journal is kept",
                    signal.as_str()
                )
                .ok();
                return Ok(signal.exit_code());
            }
        }
    }

    if failed { Ok(1) } else { Ok(0) }
}

/// Outcome of one journal's claim, owner check, and replay.
enum ReplayStep {
    /// The journal was replayed and removed.
    Settled,
    /// The journal was skipped because another process owns it.
    Skipped,
    /// The journal remains, with the reason it must stay.
    Kept(String),
    /// A signal stopped the replay.
    Interrupted(Signal),
}

impl Recovery<'_> {
    /// Claims, checks, and replays one journal.
    async fn replay_path(
        &self,
        path: &camino::Utf8Path,
        cancellation: &Cancellation,
        stdout: &mut impl Write,
    ) -> ReplayStep {
        // The claim is acquired before the owner check: it excludes a second
        // recover process for the whole check-and-replay window, which a plain
        // re-read cannot do.
        let claim = match self.store.claim(path) {
            Ok(Some(claim)) => claim,
            Ok(None) => {
                writeln!(stdout, "skipping {path}: another recovery holds its claim").ok();
                return ReplayStep::Skipped;
            }
            Err(error) => {
                return ReplayStep::Kept(format!("the claim could not be taken: {error}"));
            }
        };
        let step = match self.store.load(path) {
            Ok(record) => match replay_permission(record.owner, self.force) {
                ReplayPermission::Live => {
                    writeln!(stdout, "skipping {path}: its owning run is still alive").ok();
                    ReplayStep::Skipped
                }
                ReplayPermission::Unidentified => {
                    let diagnostic = ownerless_journal_diagnostic(path);
                    writeln!(stdout, "{diagnostic}").ok();
                    ReplayStep::Kept(String::from(
                        "the owning process could not be identified; rerun `mriya recover \
                         --force` once no run is active",
                    ))
                }
                ReplayPermission::Allowed => match self.replay(path, cancellation, stdout).await {
                    ReplayOutcome::Settled => ReplayStep::Settled,
                    ReplayOutcome::Kept(reason) => ReplayStep::Kept(reason),
                    ReplayOutcome::Interrupted(signal) => ReplayStep::Interrupted(signal),
                },
            },
            Err(error) => ReplayStep::Kept(format!("could not read {path}: {error}")),
        };
        drop(claim);
        step
    }
}

/// The state shared by every journal replay in one command.
struct Recovery<'a> {
    /// Journals to open and remove.
    store: &'a JournalStore,
    /// Backend that performs the ownership-aware cleanup.
    backend: &'a ScalewayBackend,
    /// Cache volume identifier configured outside the journal, if any.
    configured: Option<&'a str>,
    /// Whether to replay a journal whose owning process could not be
    /// identified.
    force: bool,
}

/// Marks a volume named in configuration as retained before recovery cleanup.
///
/// The journal can still say `Owned` when promoting a formatted `init` volume
/// failed and cleanup could not persist the retry. Replaying that journal must
/// not delete a volume the user has configured as a cache, so the in-memory
/// disposition takes precedence for this replay even if the journal cannot be
/// updated.
fn retain_configured_volume(ledger: &ResourceLedger, configured: Option<&str>) {
    let Some(volume_id) = configured else {
        return;
    };
    for kind in [ResourceKind::InstanceVolume, ResourceKind::BlockVolume] {
        if ledger
            .find(kind, volume_id)
            .is_some_and(|entry| entry.disposition == Disposition::Owned)
        {
            let _promotion = ledger.promote(kind, volume_id, Disposition::Retained);
        }
    }
}

/// Preserves an init volume whose formatting may have completed.
///
/// A crash after mkfs but before the promotion was written leaves the journal
/// with `format_pending` set and the volume marked owned. Recovery must treat
/// that volume as retained: it may already hold the user's cache data.
fn preserve_formatted_volume(ledger: &ResourceLedger) {
    if !ledger.has_format_pending() {
        return;
    }
    for entry in ledger.entries_with(Disposition::Owned) {
        if entry.resource.kind() == ResourceKind::InstanceVolume {
            let _promotion = ledger.promote(
                ResourceKind::InstanceVolume,
                entry.resource.id(),
                Disposition::Retained,
            );
        }
    }
}

/// Result of replaying one journal.
enum ReplayOutcome {
    /// Cleanup verified every postcondition and the journal is removed.
    Settled,
    /// The journal remains, with the reason it must stay.
    Kept(String),
    /// A signal stopped the replay; the journal remains and the process exits
    /// with the signal's status.
    Interrupted(Signal),
}

impl Recovery<'_> {
    /// Replays one journal, keeping it when cleanup cannot be verified.
    ///
    /// A second signal stops the replay: cleanup is dropped mid-flight and the
    /// journal is kept, so the run that is being interrupted can be finished
    /// later by `mriya recover` rather than half-cleaned now.
    async fn replay(
        &self,
        path: &camino::Utf8Path,
        cancellation: &Cancellation,
        stdout: &mut impl Write,
    ) -> ReplayOutcome {
        let Ok((record, sink)) = self.store.open(path) else {
            return ReplayOutcome::Kept(String::from("the journal could not be opened"));
        };
        let tag = record.allocation.clone();
        let ledger = record.into_ledger(sink);
        // A configured cache volume must never be deleted, even when a failed
        // retention write left the journal describing it as owned.
        retain_configured_volume(
            &ledger,
            mriya::ConfigStore::new()
                .current_volume_id()
                .ok()
                .flatten()
                .or_else(|| self.configured.map(str::to_owned))
                .as_deref(),
        );
        preserve_formatted_volume(&ledger);
        // The first signal is handled between journals; only a second signal
        // stops cleanup that has already started, so a replay is not abandoned
        // half-way through.
        let cleanup = tokio::select! {
            result = self.backend.cleanup(&ledger) => result,
            () = cancellation.repeated() => {
                return ReplayOutcome::Interrupted(
                    cancellation.signal().unwrap_or(Signal::Interrupt),
                );
            }
        };
        let report = match cleanup {
            Ok(report) => report,
            Err(failure) => {
                writeln!(stdout, "recovery of {tag} failed: {failure}").ok();
                return ReplayOutcome::Kept(String::from(
                    "cleanup could not verify every resource",
                ));
            }
        };
        report_recovered(stdout, &tag, &report, self.configured);
        // Only a *retained* volume must be configured before the journal can
        // go: a borrowed volume is someone else's, and its identifier will
        // never appear in this machine's configuration.
        let retained = ledger.entries_with(mriya::Disposition::Retained);
        // Configuration may have been updated while the replay ran, so the
        // value is re-read rather than trusted from command start.
        let configured = mriya::ConfigStore::new()
            .current_volume_id()
            .ok()
            .flatten()
            .or_else(|| self.configured.map(str::to_owned));
        if retained
            .iter()
            .any(|entry| configured.as_deref() != Some(entry.resource.id()))
        {
            return ReplayOutcome::Kept(String::from(
                "a retained volume is not recorded in configuration yet",
            ));
        }
        if let Err(error) = ledger.resolve_outcome() {
            return ReplayOutcome::Kept(format!(
                "the resolved outcome could not be written: {message}",
                message = error.message
            ));
        }
        match ledger.clear_journal() {
            Ok(ClearOutcome::Cleared) => {}
            Ok(ClearOutcome::KeptUnknownOutcome) => {
                return ReplayOutcome::Kept(String::from(
                    "an allocation outcome is unknown; the journal is kept",
                ));
            }
            Err(error) => {
                return ReplayOutcome::Kept(format!(
                    "the journal could not be removed: {message}",
                    message = error.message
                ));
            }
        }
        ReplayOutcome::Settled
    }
}

/// Returns the cache volume ID configured outside the journal, if any.
fn configured_volume_id(config: &ScalewayConfig) -> Option<String> {
    let from_file = mriya::ConfigStore::new().current_volume_id().ok().flatten();
    from_file.or_else(|| config.default_volume_id.clone())
}

#[cfg(test)]
mod tests;
