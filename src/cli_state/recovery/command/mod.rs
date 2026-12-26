//! The `mriya recover` command workflow.
//!
//! The command resolves the journal store, builds the provider backend, and
//! replays each journal through the engine. Every ambient dependency — the
//! environment, the configuration, and the process identity — is a parameter
//! here, so a test can drive the whole workflow without reading the process
//! environment or contacting a provider. Production constructs those values in
//! the binary entry point, renders the returned [`RecoveryReport`], and writes
//! it to standard output.
//!
//! Exit status is decided by [`recover_exit_code`], a pure function of the
//! outcomes the replay loop collected, so the policy can be asserted without
//! running a replay.

use mriya::{
    Cancellation,
    JournalStore,
    ScalewayBackend,
    Signal,
    recovery::{AmbientIdentity, OverrideConflict, RecoveryEvent, RecoveryReport, ReplayStep},
};

use super::{
    ConfigLoader,
    EffectiveVolumeId,
    JournalCleanup,
    LiveVolumeId,
    Recovery,
    configured_volume_id,
};
use crate::CliError;

/// Failure a `mriya recover` command reports beyond a typed report.
#[derive(Debug)]
pub(crate) enum RecoverError {
    /// The command could not start or could not list its journals.
    Cli(CliError),
    /// Operator resolutions for one allocation tag contradict each other.
    Conflict(OverrideConflict),
}

impl From<CliError> for RecoverError {
    fn from(error: CliError) -> Self { Self::Cli(error) }
}

impl From<OverrideConflict> for RecoverError {
    fn from(conflict: OverrideConflict) -> Self { Self::Conflict(conflict) }
}

/// Lists the journals a store holds, mapping the failure for the command.
///
/// An unlistable directory is a configuration failure: recovery cannot claim
/// to have replayed every journal when it could not see them.
pub(crate) fn recovery_paths(store: &JournalStore) -> Result<Vec<camino::Utf8PathBuf>, CliError> {
    store
        .journals()
        .map_err(|error| CliError::Config(error.to_string()))
}

/// Inputs the recovery command needs, gathered so its signature stays short.
pub(crate) struct RecoverInputs<'a, E: mockable::Env> {
    /// Environment that resolves the state directory.
    pub(crate) env: &'a E,
    /// Loader that reads the merged configuration on each read.
    pub(crate) load_config: ConfigLoader,
    /// Signal view used to stop between journals and during cleanup.
    pub(crate) cancellation: &'a Cancellation,
    /// Whether to replay journals whose owning process could not be identified.
    pub(crate) force: bool,
    /// Explicit operator resolutions for journals whose root is unproven.
    pub(crate) root_resolutions: &'a [(mriya::AllocationTag, crate::cli::UnprovenRootResolution)],
    /// Explicit operator resolutions for journals reporting an unaccounted
    /// public address.
    pub(crate) address_resolutions: &'a [(
        mriya::AllocationTag,
        crate::cli::UnaccountedAddressResolution,
    )],
}

/// Replays every recovery journal and returns its typed report.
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
/// `load_config` is invoked once to build the backend and again by settlement
/// for each journal, so a setting recorded during cleanup is seen rather than
/// a stale value.
///
/// # Errors
///
/// Returns [`CliError`] when configuration, the journal directory, or the
/// backend cannot be used, and [`OverrideConflict`] when operator resolutions
/// contradict each other. Residual resources are reported as a kept outcome in
/// the typed report rather than as a configuration error.
pub(crate) async fn recover_command<E: mockable::Env>(
    inputs: RecoverInputs<'_, E>,
) -> Result<RecoveryReport, RecoverError> {
    let RecoverInputs {
        env,
        load_config,
        cancellation,
        force,
        root_resolutions,
        address_resolutions,
    } = inputs;
    super::root_resolution::validate_unique(root_resolutions)?;
    super::address_resolution::validate_unique(address_resolutions)?;
    let store = JournalStore::from_env(env).map_err(|error| CliError::Config(error.to_string()))?;
    let paths = recovery_paths(&store)?;
    if paths.is_empty() {
        return Ok(RecoveryReport {
            events: vec![RecoveryEvent::NoJournals {
                root: store.root().to_path_buf(),
            }],
            outcomes: Vec::new(),
        });
    }
    let config = load_config().map_err(|error| CliError::Config(error.to_string()))?;
    let backend = ScalewayBackend::new(config.clone())
        .map_err(|error| CliError::Backend(error.to_string()))?;
    let config_source = LiveVolumeId::with_loader(load_config);
    let configured = configured_volume_id(&config);
    let recovery: Recovery<'_, ScalewayBackend, LiveVolumeId> = Recovery {
        store: &store,
        backend: &backend,
        config: &config_source,
        configured: configured.as_deref(),
        force,
        identity: &AmbientIdentity,
        root_resolutions,
        address_resolutions,
    };
    Ok(replay_journals(&recovery, &paths, cancellation).await)
}

/// Replays each journal and returns its typed report.
///
/// Reporting is this loop's job; the exit status is decided only by
/// [`recover_exit_code`], a pure function of the outcomes it collected.
pub(crate) async fn replay_journals<B, C>(
    recovery: &Recovery<'_, B, C>,
    paths: &[camino::Utf8PathBuf],
    cancellation: &Cancellation,
) -> RecoveryReport
where
    B: JournalCleanup,
    C: EffectiveVolumeId,
{
    let mut report = RecoveryReport {
        events: Vec::with_capacity(paths.len()),
        outcomes: Vec::with_capacity(paths.len()),
    };
    for path in paths {
        if let Some(signal) = cancellation.signal() {
            report.events.push(RecoveryEvent::StoppedBefore {
                signal,
                path: path.clone(),
            });
            report.outcomes.push(ReplayStep::Interrupted(signal));
            return report;
        }
        let result = recovery.replay_path(path, cancellation).await;
        report.events.extend(result.events);
        match &result.step {
            ReplayStep::Kept(reason) => {
                report.events.push(RecoveryEvent::JournalKept {
                    path: path.clone(),
                    reason: reason.clone(),
                });
            }
            ReplayStep::Interrupted(signal) => {
                report
                    .events
                    .push(RecoveryEvent::InterruptedWhileReplaying {
                        signal: *signal,
                        path: path.clone(),
                    });
                report.outcomes.push(result.step);
                return report;
            }
            ReplayStep::Settled | ReplayStep::Skipped => {}
        }
        report.outcomes.push(result.step);
    }
    report
}

/// Returns the command status for the outcomes it observed.
///
/// An interrupted replay keeps the signal's conventional status so a caller
/// can tell an interruption from a failure; any journal left in place is a
/// failure (status 1); a run that settled or skipped every journal succeeds.
pub(crate) fn recover_exit_code(outcomes: &[ReplayStep]) -> i32 {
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

#[cfg(test)]
mod tests;
