//! Dispatching and recording one prepared run.
//!
//! Preparation lives in `run`; this module owns the execution path: building
//! the orchestrator from the injected environment and clock, staging when a
//! manifest is recorded, and reconciling the run result with the manifest
//! write.

use std::{io, sync::Arc};

use camino::Utf8Path;
use mriya::{
    Cancellation,
    InstanceRequest,
    ResourceLedger,
    RunError,
    RunGate,
    RunInputs,
    RunManifest,
    RunOrchestrator,
    RunRecorder,
    ScalewayBackendError,
    SourceEnvironment,
    StderrReporter,
    provenance::{Clock, SourceIdentity, stage_working_tree},
    sync::{CommandRunner, DeadlineCommandRunner, RemoteCommandOutput, Syncer},
};

use super::{STAGING_FAILED_MESSAGE, staging_status, write_manifest};
use crate::CliError;

/// Adapts a `'static` borrowed clock to the orchestrator's shared handle.
struct BorrowedClock(&'static dyn Clock);

impl Clock for BorrowedClock {
    fn now_rfc3339(&self) -> String { self.0.now_rfc3339() }

    fn now_instant(&self) -> std::time::Instant { self.0.now_instant() }

    fn now_unix_seconds(&self) -> Result<u64, mriya::provenance::ClockError> {
        self.0.now_unix_seconds()
    }
}

/// The constructed backend, syncer and gate one command dispatches with.
pub(super) struct RunSetup<'a, B, R: CommandRunner> {
    /// The backend adapter.
    pub(super) backend: B,
    /// The syncer bounded by the declared lifetime.
    pub(super) syncer: Syncer<R>,
    /// The request that will create the instance.
    pub(super) request: &'a InstanceRequest,
    /// The run's journal-backed ownership ledger.
    pub(super) ledger: &'a ResourceLedger,
    /// Cancellation view shared with the signal listener.
    pub(super) cancellation: &'a Cancellation,
    /// The gate bounding the run and carrying its cancellation flag.
    pub(super) gate: RunGate,
    /// The workspace to send.
    pub(super) source: &'a Utf8Path,
    /// The rendered remote command.
    pub(super) remote_command: &'a str,
    /// Environment used for identity expansion.
    pub(super) env: Arc<dyn mockable::Env>,
    /// Wall-clock source for recorded timestamps.
    pub(super) clock: &'static dyn Clock,
}

/// The manifest and command a recorded run writes with.
pub(super) struct RecordedRun<'a> {
    /// Path the manifest is written to.
    pub(super) manifest_path: &'a str,
    /// The command the manifest records.
    pub(super) command: &'a [String],
    /// The manifest to update.
    pub(super) manifest: RunManifest,
}

/// Runs one command without recording a manifest.
pub(super) async fn run_unrecorded(
    setup: RunSetup<'_, mriya::ScalewayBackend, DeadlineCommandRunner>,
) -> Result<i32, CliError> {
    let RunSetup {
        backend,
        syncer,
        request,
        ledger,
        cancellation,
        gate,
        source,
        remote_command,
        env,
        clock,
    } = setup;
    let orchestrator = RunOrchestrator::new(backend, syncer)
        .with_reporter(Arc::new(StderrReporter::new(io::stderr())))
        .with_gate(gate)
        .with_shared_env(env)
        .with_shared_clock(Arc::new(BorrowedClock(clock)));
    let inputs = RunInputs {
        request,
        ledger,
        source: source.into(),
        remote_command,
        cancellation,
        staged: false,
    };
    let outcome = orchestrator.execute_owned(inputs).await?;
    super::report_warnings(&outcome.warnings);
    outcome.output.exit_code.ok_or(CliError::MissingExitCode)
}

/// Returns a syncer that exports a staged source's identity to remote commands.
pub(super) fn with_staged_source<R: CommandRunner>(
    syncer: Syncer<R>,
    identity: &SourceIdentity,
) -> Syncer<R> {
    syncer.with_source_environment(SourceEnvironment::from_identity(identity))
}

/// Runs one command while recording its provenance manifest.
///
/// Generic over the backend and runner so the production staging and
/// source-environment wiring can be exercised without provider access: the
/// CLI calls it with `ScalewayBackend` and `DeadlineCommandRunner`, while a
/// unit test supplies scripted doubles.
///
/// # Errors
///
/// Returns the staging, run or manifest failure the CLI reports.
pub(super) async fn run_recorded<B, R>(
    setup: RunSetup<'_, B, R>,
    manifest_run: RecordedRun<'_>,
) -> Result<i32, CliError>
where
    B: mriya::Backend<Error = ScalewayBackendError> + mriya::VolumeBackend,
    R: CommandRunner,
{
    let RunSetup {
        backend,
        syncer,
        request,
        ledger,
        cancellation,
        gate,
        source,
        remote_command,
        env,
        clock,
    } = setup;
    let RecordedRun {
        manifest_path,
        command,
        mut manifest,
    } = manifest_run;
    let staged = match stage_working_tree(source, &syncer) {
        Ok(staged) => staged,
        Err(err) => return Err(staging_failure(manifest_path, &mut manifest, &err, clock)),
    };
    let staged_root = staged.root().to_path_buf();
    manifest.sources.push(staged.identity().clone());
    let recorded_syncer = with_staged_source(syncer, staged.identity());

    let orchestrator = RunOrchestrator::new(backend, recorded_syncer)
        .with_reporter(Arc::new(StderrReporter::new(io::stderr())))
        .with_gate(gate)
        .with_shared_env(env)
        .with_shared_clock(Arc::new(BorrowedClock(clock)));
    let inputs = RunInputs {
        request,
        ledger,
        source: (&staged_root).into(),
        remote_command,
        cancellation,
        staged: true,
    };
    let result = {
        let mut recorder = RunRecorder::new(&mut manifest, command.to_vec());
        orchestrator.execute_recorded(&inputs, &mut recorder).await
    };
    drop(staged);
    let written = write_manifest(manifest_path, &manifest);
    let output = finish_recorded_run(result, written)?;
    output.exit_code.ok_or(CliError::MissingExitCode)
}

/// Reconciles the run result with the manifest write outcome.
///
/// If both fail, both diagnostics are reported rather than discarding the
/// run's error behind the manifest error.
pub(super) fn finish_recorded_run(
    result: Result<RemoteCommandOutput, RunError<ScalewayBackendError>>,
    written: Result<(), CliError>,
) -> Result<RemoteCommandOutput, CliError> {
    match (result, written) {
        (Ok(output), Ok(())) => Ok(output),
        (Err(err), Ok(())) => Err(err.into()),
        (Ok(_), Err(err)) => Err(err),
        (Err(run_err), Err(manifest_err)) => Err(CliError::Manifest(format!(
            "{run_err}; additionally, the manifest could not be written: {manifest_err}"
        ))),
    }
}

/// Records a staging failure and returns the error to report.
pub(super) fn staging_failure(
    manifest_path: &str,
    manifest: &mut RunManifest,
    err: &mriya::ProvenanceError,
    clock: &dyn Clock,
) -> CliError {
    manifest.set_outcome_at(
        mriya::provenance::OutcomeRecord::new(
            staging_status(err),
            None,
            Some(String::from(STAGING_FAILED_MESSAGE)),
        ),
        clock.now_rfc3339(),
    );
    match write_manifest(manifest_path, manifest) {
        Ok(()) => CliError::Provenance(err.to_string()),
        Err(manifest_err) => CliError::Manifest(format!(
            "{err}; additionally, the manifest could not be written: {manifest_err}"
        )),
    }
}
