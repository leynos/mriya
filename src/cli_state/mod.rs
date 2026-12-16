//! Ledger creation and the `mriya recover` command.
//!
//! `run` and `init` open a journal-backed ledger before provisioning, and
//! `recover` replays every journal left behind. Recovery never deletes a
//! retained volume: it verifies the volume is present and detached, prints the
//! configuration setting that would make it reusable, and removes the journal
//! only after cleanup verified its postconditions.
//!
//! Cleanup and settlement are separate decisions. Cleanup acts on the
//! dispositions recorded in the journal, preserving a cache whose formatting
//! may have started while leaving the helper instance's local root owned.
//! Settlement then reads the effective configuration again and keeps the
//! journal until every retained volume it verified is recorded there, so a
//! setting removed during cleanup cannot settle the journal. Owned-volume
//! deletion shares a cross-process guard with configuration writes, which
//! closes the race between configuring a cache and cleanup deleting it.

use std::{
    io::{self, Write},
    sync::Arc,
};

use mriya::{
    AllocationScope,
    AllocationTag,
    Cancellation,
    Disposition,
    JournalError,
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

use recovery::{EffectiveVolumeId, JournalCleanup, LiveVolumeId, Recovery, ReplayStep};

/// Opens a journal-backed ledger for a new allocation.
///
/// # Parameters
///
/// - `scope`: the zone and project every recorded resource belongs to.
/// - `env`: environment that resolves the state directory.
///
/// # Errors
///
/// Returns [`CliError::Config`] when the state directory cannot be resolved.
pub(crate) fn open_ledger(
    scope: AllocationScope,
    env: &impl mockable::Env,
) -> Result<ResourceLedger, CliError> {
    let store = JournalStore::from_env(env).map_err(|error| CliError::Config(error.to_string()))?;
    Ok(open_ledger_with(&store, scope))
}

/// Opens a journal-backed ledger in an explicit store.
fn open_ledger_with(store: &JournalStore, scope: AllocationScope) -> ResourceLedger {
    let tag = AllocationTag::generate();
    let journal = store.handle(&tag);
    let sink: Arc<dyn LedgerSink> = Arc::new(journal);
    ResourceLedger::with_tag(scope, tag, Some(sink))
}

/// Warns on `target` when earlier runs left recovery journals behind.
///
/// # Parameters
///
/// - `env`: environment that resolves the state directory.
/// - `target`: writer that receives the warning, if any journals remain.
///
/// # Returns
///
/// `Ok(())` after any warning was written, including when no journal exists.
///
/// # Errors
///
/// Returns the store-resolution or journal-listing failure instead of dropping
/// it. A caller that cannot check for pending journals would otherwise report a
/// clean run while leaving resources recovery has not reconciled; the caller
/// decides whether that is fatal or only a warning.
pub(crate) fn warn_about_pending_journals(
    env: &impl mockable::Env,
    target: &mut impl Write,
) -> Result<(), JournalError> {
    let store = JournalStore::from_env(env)?;
    let paths = store.journals()?;
    warn_with(&store, &paths, target);
    Ok(())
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
    let store = recovery_store(&mockable::DefaultEnv)?;
    let paths = recovery_paths(&store)?;
    let mut stdout = io::stdout();
    if paths.is_empty() {
        writeln!(stdout, "no recovery journals found in {}", store.root()).ok();
        return Ok(0);
    }
    let (backend, configured) = live_recovery_backend()?;
    let config_source = LiveVolumeId;
    let recovery: Recovery<'_, ScalewayBackend, LiveVolumeId> = Recovery {
        store: &store,
        backend: &backend,
        config: &config_source,
        configured: configured.as_deref(),
        force,
    };
    replay_journals(&recovery, &paths, cancellation, &mut stdout).await
}

/// Resolves the journal store from the injected environment.
fn recovery_store(env: &impl mockable::Env) -> Result<JournalStore, CliError> {
    JournalStore::from_env(env).map_err(|error| CliError::Config(error.to_string()))
}

/// Lists the journals the store holds, or reports why it cannot.
fn recovery_paths(store: &JournalStore) -> Result<Vec<camino::Utf8PathBuf>, CliError> {
    store
        .journals()
        .map_err(|error| CliError::Config(error.to_string()))
}

/// Builds the provider backend and the cache ID configuration captures.
///
/// Loading configuration and building a backend is the expensive half of a
/// recovery, so it happens only once at least one journal exists.
fn live_recovery_backend() -> Result<(ScalewayBackend, Option<String>), CliError> {
    let config = ScalewayConfig::load_without_cli_args()
        .map_err(|error| CliError::Config(error.to_string()))?;
    let backend = ScalewayBackend::new(config.clone())
        .map_err(|error| CliError::Backend(error.to_string()))?;
    Ok((backend, configured_volume_id(&config)))
}

/// Replays each journal and returns the command's exit status.
///
/// Reporting is this loop's job; the status is decided only by
/// [`recover_exit_code`], a pure function of the outcomes it collected.
async fn replay_journals<B, C>(
    recovery: &Recovery<'_, B, C>,
    paths: &[camino::Utf8PathBuf],
    cancellation: &Cancellation,
    stdout: &mut impl Write,
) -> Result<i32, CliError>
where
    B: JournalCleanup,
    C: EffectiveVolumeId,
{
    let mut outcomes = Vec::with_capacity(paths.len());
    for path in paths {
        if let Some(signal) = cancellation.signal() {
            writeln!(
                stdout,
                "{} received; stopped before replaying {path}",
                signal.as_str()
            )
            .ok();
            outcomes.push(ReplayStep::Interrupted(signal));
            return Ok(recover_exit_code(&outcomes));
        }
        let step = recovery.replay_path(path, cancellation, stdout).await;
        match &step {
            ReplayStep::Kept(reason) => {
                writeln!(stdout, "journal kept at {path}: {reason}").ok();
            }
            ReplayStep::Interrupted(signal) => {
                writeln!(
                    stdout,
                    "{} received while replaying {path}; the journal is kept",
                    signal.as_str()
                )
                .ok();
                outcomes.push(step);
                return Ok(recover_exit_code(&outcomes));
            }
            ReplayStep::Settled | ReplayStep::Skipped => {}
        }
        outcomes.push(step);
    }
    Ok(recover_exit_code(&outcomes))
}

/// Returns the command status for the outcomes it observed.
///
/// An interrupted replay keeps the signal's conventional status so a caller
/// can tell an interruption from a failure; any journal left in place is a
/// failure (status 1); a run that settled or skipped every journal succeeds.
fn recover_exit_code(outcomes: &[ReplayStep]) -> i32 {
    outcomes.iter().fold(0, |status, outcome| match outcome {
        ReplayStep::Interrupted(signal) => exit_code_for_signal(*signal),
        ReplayStep::Kept(_) => 1,
        ReplayStep::Settled | ReplayStep::Skipped => status,
    })
}

/// Maps a signal to the exit status this adapter reports.
///
/// The mapping lives here rather than in the domain signal type: it is a
/// shell-facing convention, not part of what a signal means to the workflow.
const fn exit_code_for_signal(signal: Signal) -> i32 {
    match signal {
        Signal::Interrupt => 130,
        Signal::Terminate => 143,
    }
}

/// Marks a volume named in configuration as retained before recovery cleanup.
///
/// The journal can still say `Owned` when promoting a formatted `init` volume
/// failed and cleanup could not persist the retry. Replaying that journal must
/// not delete a volume the user has configured as a cache, so the in-memory
/// disposition takes precedence for this replay even if the journal cannot be
/// updated.
///
/// # Returns
///
/// A warning for each promotion whose durable write failed. The in-memory
/// disposition is already `Retained`, so cleanup still preserves the volume;
/// the journal may keep it as `Owned`, and the caller must keep the journal
/// while reporting that a later replay could delete the cache.
///
/// # Errors
///
/// Returns a warning rather than failing the replay: the volume is preserved
/// in this process regardless, and refusing the whole replay would stop the
/// helper-instance cleanup that is still safe to run.
fn retain_configured_volume(ledger: &ResourceLedger, configured: Option<&str>) -> Vec<String> {
    let Some(volume_id) = configured else {
        return Vec::new();
    };
    [ResourceKind::InstanceVolume, ResourceKind::BlockVolume]
        .into_iter()
        .filter(|kind| {
            ledger
                .find(*kind, volume_id)
                .is_some_and(|entry| entry.disposition == Disposition::Owned)
        })
        .filter_map(|kind| {
            ledger
                .promote(kind, volume_id, Disposition::Retained)
                .err()
                .map(|error| {
                    format!(
                        "the configured volume {volume_id} was preserved in memory, but its \
                         retention could not be written to the journal: {error}"
                    )
                })
        })
        .collect()
}

/// Preserves the init cache volume whose formatting may have completed.
///
/// A crash after mkfs but before the promotion was written leaves the journal
/// with `format_pending` set and the cache volume marked owned. Recovery must
/// treat that volume as retained: it may already hold the user's cache data.
/// The marker records the cache volume's identifier, so recovery promotes
/// exactly that volume; the order in which entries were recorded cannot select
/// a different one.
///
/// Only the cache is promoted. `init` also records the helper instance's local
/// root as another owned `InstanceVolume`; promoting the root too would both
/// disable its cleanup and keep the journal waiting for a root that is never
/// configured.
///
/// Journals written before the marker carried an identifier keep the old
/// behaviour: the first recorded `InstanceVolume` stands in for the cache,
/// which is the ordering those journals relied on. That fallback is the
/// compatibility path only; a journal that names its cache never uses it.
fn preserve_formatted_volume(ledger: &ResourceLedger) {
    if !ledger.has_format_pending() {
        return;
    }
    let Some(volume_id) = formatted_volume_id(ledger) else {
        return;
    };
    // The recorded cache may already have been promoted by the configured-ID
    // policy above; only an owned entry needs the format marker's promotion.
    let is_owned = ledger
        .find(ResourceKind::InstanceVolume, &volume_id)
        .is_some_and(|entry| entry.disposition == Disposition::Owned);
    if is_owned {
        let _promotion = ledger.promote(
            ResourceKind::InstanceVolume,
            &volume_id,
            Disposition::Retained,
        );
    }
}

/// Returns the cache volume the format marker names, or its legacy stand-in.
///
/// A journal written by this build records the cache identifier with the
/// marker. A legacy journal only sets the marker, so the first recorded
/// `InstanceVolume` stands in for the cache, mirroring the order `init` used
/// before the identifier was stored. A named identifier that matches no
/// recorded entry returns `Some` and promotes nothing, so the fallback cannot
/// silently select the helper root instead.
fn formatted_volume_id(ledger: &ResourceLedger) -> Option<String> {
    ledger.format_pending_volume().or_else(|| {
        ledger
            .entries()
            .into_iter()
            .find(|entry| entry.resource.kind() == ResourceKind::InstanceVolume)
            .map(|entry| entry.resource.id().to_owned())
    })
}

/// Returns the cache volume ID the run selects, if any.
///
/// `config` is the merged configuration the run uses, where
/// `SCW_DEFAULT_VOLUME_ID` overrides the file. Reading the file separately
/// would protect only its value and miss an environment-selected cache.
fn configured_volume_id(config: &ScalewayConfig) -> Option<String> {
    config
        .default_volume_id
        .clone()
        .filter(|volume_id| !volume_id.trim().is_empty())
}

#[cfg(test)]
mod config_tests;
#[cfg(test)]
mod tests;
