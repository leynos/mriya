//! Owner-permission policy, journal replay, and result reporting for
//! `mriya recover`.
//!
//! The journal loop lives in the parent module; this module holds the pure
//! decision about whether a recorded owner permits replay, the machinery that
//! claims, cleans up, and settles one journal, and the rendering of a verified
//! recovery.

use std::io::Write;

use camino::Utf8Path;
use mriya::{
    AllocationTag,
    Backend,
    Cancellation,
    CleanupReport,
    ClearOutcome,
    ConfigWriter,
    Disposition,
    JournalStore,
    ResourceLedger,
    ScalewayBackend,
    Signal,
    recovery::ProcessIdentity,
};

use super::{preserve_formatted_volume, retain_configured_volume};

/// How a journal's recorded owner permits replay.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ReplayPermission {
    /// The recorded owner is not running, or no override was needed.
    Allowed,
    /// The recorded owner is still running; the journal is in use.
    Live,
    /// No owner could be recorded, so the journal may belong to a live run.
    Unidentified,
}

/// Decides whether a journal's owner permits replay.
///
/// A journal without an owner cannot distinguish a live run from an abandoned
/// one on hosts where `/proc` is unavailable, so it is replayed only when the
/// operator asserted with `force` that no run owns it. A journal whose owner is
/// demonstrably alive is skipped even then.
pub(super) fn replay_permission(owner: Option<ProcessIdentity>, force: bool) -> ReplayPermission {
    match owner {
        Some(identity) if identity.is_alive() => ReplayPermission::Live,
        Some(_) => ReplayPermission::Allowed,
        None if force => ReplayPermission::Allowed,
        None => ReplayPermission::Unidentified,
    }
}

/// Builds the diagnostic for an ownerless journal kept without `--force`.
pub(super) fn ownerless_journal_diagnostic(path: &Utf8Path) -> String {
    format!(
        "keeping {path}: its owning process could not be identified, so it may belong to a \
         live run; confirm no run owns it and rerun `mriya recover --force`"
    )
}

/// Prints the result of one verified recovery.
pub(super) fn report_recovered(
    stdout: &mut impl Write,
    tag: &AllocationTag,
    report: &CleanupReport,
    configured: Option<&str>,
) {
    writeln!(stdout, "recovered {tag}").ok();
    for resource in &report.removed {
        writeln!(stdout, "  removed {resource}").ok();
    }
    for resource in &report.preserved {
        writeln!(
            stdout,
            "  retained {resource}; configure it with default_volume_id = \"{id}\" \
             or SCW_DEFAULT_VOLUME_ID={id}",
            id = resource.id()
        )
        .ok();
        if configured != Some(resource.id()) {
            writeln!(
                stdout,
                "  the journal is kept until {id} is recorded in configuration",
                id = resource.id()
            )
            .ok();
        }
    }
    for warning in &report.warnings {
        writeln!(stdout, "  warning: {warning}").ok();
    }
}

/// Outcome of one journal's claim, owner check, and replay.
pub(super) enum ReplayStep {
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
    pub(super) async fn replay_path(
        &self,
        path: &Utf8Path,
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

/// The journal being replayed: its tag and its ownership ledger.
#[derive(Clone, Copy)]
struct ReplayTarget<'a> {
    /// Allocation tag of the journal, used in diagnostics.
    tag: &'a AllocationTag,
    /// Resources the journal recorded.
    ledger: &'a ResourceLedger,
}

/// The state shared by every journal replay in one command.
pub(super) struct Recovery<'a> {
    /// Journals to open and remove.
    pub(super) store: &'a JournalStore,
    /// Backend that performs the ownership-aware cleanup.
    pub(super) backend: &'a ScalewayBackend,
    /// Cache volume identifier configured outside the journal, if any.
    pub(super) configured: Option<&'a str>,
    /// Whether to replay a journal whose owning process could not be
    /// identified.
    pub(super) force: bool,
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
        path: &Utf8Path,
        cancellation: &Cancellation,
        stdout: &mut impl Write,
    ) -> ReplayOutcome {
        let (tag, ledger) = match self.open_replay_ledger(path) {
            Ok(opened) => opened,
            Err(outcome) => return outcome,
        };
        let target = ReplayTarget {
            tag: &tag,
            ledger: &ledger,
        };
        let report = match self.verified_cleanup(target, cancellation, stdout).await {
            Ok(report) => report,
            Err(outcome) => return outcome,
        };
        report_recovered(stdout, &tag, &report, self.configured);
        self.settle(&ledger)
    }

    /// Opens one journal and applies the in-memory preservation policy.
    ///
    /// A configured cache volume must never be deleted, even when a failed
    /// retention write left the journal describing it as owned.
    fn open_replay_ledger(
        &self,
        path: &Utf8Path,
    ) -> Result<(AllocationTag, ResourceLedger), ReplayOutcome> {
        let Ok((record, sink)) = self.store.open(path) else {
            return Err(ReplayOutcome::Kept(String::from(
                "the journal could not be opened",
            )));
        };
        let tag = record.allocation.clone();
        let ledger = record.into_ledger(sink);
        retain_configured_volume(&ledger, self.current_configured().as_deref());
        preserve_formatted_volume(&ledger);
        Ok((tag, ledger))
    }

    /// Returns the cache volume identifier configured right now, if any.
    ///
    /// Configuration may have been updated while the replay ran, so the value
    /// is re-read rather than trusted from command start.
    fn current_configured(&self) -> Option<String> {
        mriya::ConfigStore::new()
            .current_volume_id()
            .ok()
            .flatten()
            .or_else(|| self.configured.map(str::to_owned))
    }

    /// Runs ownership-aware cleanup, keeping the journal when it cannot verify.
    ///
    /// The first signal is handled between journals; only a second signal
    /// stops cleanup that has already started, so a replay is not abandoned
    /// half-way through.
    async fn verified_cleanup(
        &self,
        target: ReplayTarget<'_>,
        cancellation: &Cancellation,
        stdout: &mut impl Write,
    ) -> Result<CleanupReport, ReplayOutcome> {
        let ReplayTarget { tag, ledger } = target;
        let cleanup = tokio::select! {
            result = self.backend.cleanup(ledger) => result,
            () = cancellation.repeated() => {
                return Err(ReplayOutcome::Interrupted(
                    cancellation.signal().unwrap_or(Signal::Interrupt),
                ));
            }
        };
        cleanup.map_err(|failure| {
            writeln!(stdout, "recovery of {tag} failed: {failure}").ok();
            ReplayOutcome::Kept(String::from("cleanup could not verify every resource"))
        })
    }

    /// Removes the journal once cleanup verified and every retained volume is
    /// recorded in configuration.
    fn settle(&self, ledger: &ResourceLedger) -> ReplayOutcome {
        // Only a *retained* volume must be configured before the journal can
        // go: a borrowed volume is someone else's, and its identifier will
        // never appear in this machine's configuration.
        let configured = self.current_configured();
        if ledger
            .entries_with(Disposition::Retained)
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
            Ok(ClearOutcome::Cleared) => ReplayOutcome::Settled,
            Ok(ClearOutcome::KeptUnknownOutcome) => ReplayOutcome::Kept(String::from(
                "an allocation outcome is unknown; the journal is kept",
            )),
            Err(error) => ReplayOutcome::Kept(format!(
                "the journal could not be removed: {message}",
                message = error.message
            )),
        }
    }
}
