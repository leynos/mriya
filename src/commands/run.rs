//! The `mriya run` command.

use std::{io, sync::Arc};

use mriya::{
    Backend as _,
    Cancellation,
    ManifestMode,
    RequestRecord,
    RunGate,
    RunInputs,
    RunManifest,
    RunOrchestrator,
    RunRecorder,
    SourceEnvironment,
    StderrReporter,
    provenance::stage_working_tree,
};

use super::{
    STAGING_FAILED_MESSAGE,
    build_backend_and_request,
    build_syncer,
    current_directory,
    install_signal_stop,
    staging_status,
    write_manifest,
};
use crate::{
    CliError,
    cli::RunCommand,
    cli_args::{render_remote_command, validate_command_args},
};
#[cfg(test)]
use crate::{
    RUN_COMMAND_HOOK,
    test_backdoors::{run_fake_outcome, select_fake_outcome},
};

/// Runs the `run` subcommand.
///
/// In unit tests a hook installed in `RUN_COMMAND_HOOK` takes precedence, so
/// the dispatch can be tested without provisioning anything.
///
/// For example, with no hook installed the command is handed to
/// [`run_command`], whose exit status becomes the process status.
pub(crate) async fn exec_run(command: RunCommand) -> Result<i32, CliError> {
    #[cfg(test)]
    if let Some(hook) = RUN_COMMAND_HOOK.lock().await.as_ref() {
        return hook(command).await;
    }

    run_command(command).await
}

/// Provisions an instance, syncs the workspace, runs the command remotely,
/// and returns the remote exit code.
///
/// In a unit-test build only, an outcome selected from the environment
/// short-circuits everything below so tests can assert exit codes and streamed
/// output without cloud access. That branch is compiled out of every other
/// build; no Cargo feature or profile can enable it. Command arguments are
/// validated after the backend and syncer have been constructed.
///
/// For example, a remote command exiting 7 yields 7, so the caller can pass
/// the remote status straight through as the process exit code.
///
/// # Errors
///
/// Returns the first failure from request construction, sync configuration,
/// the remote command, or teardown.
pub(crate) async fn run_command(args: RunCommand) -> Result<i32, CliError> {
    #[cfg(test)]
    {
        if let Some(outcome) = select_fake_outcome(&mockable::DefaultEnv) {
            let mut stdout = io::stdout();
            let mut stderr = io::stderr();
            return run_fake_outcome(&args, outcome, &mut stdout, &mut stderr);
        }
    }

    let (backend, request) = build_backend_and_request(&args.overrides)?;
    let syncer = build_syncer(&request)?;
    // The manifest exists before the command and source are validated, so a
    // rejected command or an unknown working directory still leaves a failure
    // record rather than no record at all.
    let mut manifest = args
        .manifest
        .as_deref()
        .map(|_| manifest_for(&request, &backend, &syncer, args.command.clone()));
    let validated = validate_command_args(&args.command).and_then(|()| current_directory());
    let (source, remote_command) = match (validated, args.manifest.as_deref()) {
        (Ok(source), _) => (source, render_remote_command(&args.command)),
        (Err(err), Some(path)) => {
            if let Some(active) = manifest.as_mut() {
                record_cli_failure(active, &err);
                return Err(write_and_report(path, active, err));
            }
            return Err(err);
        }
        (Err(err), None) => return Err(err),
    };
    // Signal listening and process exit are process-wide side effects, so the
    // gate itself stays a pure value built from the declared deadline.
    let cancellation = Cancellation::new();
    install_signal_stop(&cancellation);
    let gate = RunGate::new(syncer.command_deadline(), Some(cancellation));

    let setup = RunSetup {
        backend,
        syncer,
        request: &request,
        gate,
        source: &source,
        remote_command: &remote_command,
    };
    match (args.manifest.as_deref(), manifest) {
        (Some(manifest_path), Some(recorded)) => {
            run_recorded(setup, &args, manifest_path, recorded).await
        }
        _ => run_unrecorded(setup).await,
    }
}

/// Builds a manifest whose request facts are already recorded.
///
/// The caller keeps it so a failure before provisioning still has somewhere to
/// record its outcome.
fn manifest_for(
    request: &mriya::InstanceRequest,
    backend: &mriya::ScalewayBackend,
    syncer: &mriya::sync::Syncer<mriya::sync::DeadlineCommandRunner>,
    command: Vec<String>,
) -> RunManifest {
    let run_id = request
        .run_id
        .clone()
        .unwrap_or_else(mriya::provenance::run_id);
    let mut manifest = RunManifest::new_at(
        run_id,
        ManifestMode::Run,
        RequestRecord::from_request(request, |kind| backend.volume_type_name(kind)),
        mriya::provenance::now_rfc3339(),
    );
    let cache = syncer.config().cache_settings(request.volume_id.clone());
    RunRecorder::new(&mut manifest, command)
        .record_request(request, &cache, |kind| backend.volume_type_name(kind));
    manifest
}

/// Records a failure that happened before an instance was requested.
fn record_cli_failure(manifest: &mut RunManifest, err: &CliError) {
    manifest.set_outcome_at(
        mriya::provenance::OutcomeRecord::new(
            mriya::provenance::RunStatus::Failed,
            None,
            Some(err.to_string()),
        ),
        mriya::provenance::now_rfc3339(),
    );
}

/// Writes the manifest and returns whichever failure must be reported.
fn write_and_report(path: &str, manifest: &RunManifest, err: CliError) -> CliError {
    match write_manifest(path, manifest) {
        Ok(()) => err,
        Err(manifest_err) => CliError::Manifest(format!(
            "{err}; additionally, the manifest could not be written: {manifest_err}"
        )),
    }
}

/// The constructed backend, syncer and gate one command dispatches with.
struct RunSetup<'a> {
    /// The Scaleway adapter.
    backend: mriya::ScalewayBackend,
    /// The syncer bounded by the declared lifetime.
    syncer: mriya::sync::Syncer<mriya::sync::DeadlineCommandRunner>,
    /// The request that will create the instance.
    request: &'a mriya::InstanceRequest,
    /// The gate bounding the run and carrying its cancellation flag.
    gate: mriya::RunGate,
    /// The workspace to send.
    source: &'a camino::Utf8Path,
    /// The rendered remote command.
    remote_command: &'a str,
}

/// Runs one command without recording a manifest.
async fn run_unrecorded(setup: RunSetup<'_>) -> Result<i32, CliError> {
    let RunSetup {
        backend,
        syncer,
        request,
        gate,
        source,
        remote_command,
    } = setup;
    let orchestrator = RunOrchestrator::new(backend, syncer)
        .with_reporter(Arc::new(StderrReporter::new(io::stderr())))
        .with_gate(gate);
    let inputs = RunInputs {
        request,
        source,
        remote_command,
        staged: false,
    };
    let output = orchestrator.execute_inputs(&inputs).await?;
    output.exit_code.ok_or(CliError::MissingExitCode)
}

/// Runs one command while recording its provenance manifest.
async fn run_recorded(
    setup: RunSetup<'_>,
    args: &RunCommand,
    manifest_path: &str,
    mut manifest: RunManifest,
) -> Result<i32, CliError> {
    let RunSetup {
        backend,
        syncer,
        request,
        gate,
        source,
        remote_command,
    } = setup;
    let staged = match stage_working_tree(source, &syncer) {
        Ok(staged) => staged,
        Err(err) => return Err(staging_failure(manifest_path, &mut manifest, &err)),
    };
    let staged_root = staged.root().to_path_buf();
    manifest.sources.push(staged.identity().clone());
    let recorded_syncer =
        syncer.with_source_environment(SourceEnvironment::from_identity(staged.identity()));

    let orchestrator = RunOrchestrator::new(backend, recorded_syncer)
        .with_reporter(Arc::new(StderrReporter::new(io::stderr())))
        .with_gate(gate);
    let inputs = RunInputs {
        request,
        source: &staged_root,
        remote_command,
        staged: true,
    };
    let result = {
        let mut recorder = RunRecorder::new(&mut manifest, args.command.clone());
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
fn finish_recorded_run(
    result: Result<mriya::sync::RemoteCommandOutput, mriya::RunError<mriya::ScalewayBackendError>>,
    written: Result<(), CliError>,
) -> Result<mriya::sync::RemoteCommandOutput, CliError> {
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
fn staging_failure(
    manifest_path: &str,
    manifest: &mut RunManifest,
    err: &mriya::ProvenanceError,
) -> CliError {
    manifest.set_outcome_at(
        mriya::provenance::OutcomeRecord::new(
            staging_status(err),
            None,
            Some(String::from(STAGING_FAILED_MESSAGE)),
        ),
        mriya::provenance::now_rfc3339(),
    );
    match write_manifest(manifest_path, manifest) {
        Ok(()) => CliError::Provenance(err.to_string()),
        Err(manifest_err) => CliError::Manifest(format!(
            "{err}; additionally, the manifest could not be written: {manifest_err}"
        )),
    }
}

#[cfg(test)]
mod tests {
    //! Reconciliation of a run's result with its manifest write.

    use mriya::{
        RunError,
        RunManifest,
        provenance::{ManifestMode, ProvenanceError, RequestRecord, RunStatus},
        sync::RemoteCommandOutput,
    };

    use super::{finish_recorded_run, staging_failure};
    use crate::CliError;

    /// A submitted-request section with the required fields.
    fn request() -> RequestRecord {
        RequestRecord {
            image_label: String::from("ubuntu"),
            instance_type: String::from("DEV1-S"),
            zone: String::from("fr-par-1"),
            architecture: String::from("x86_64"),
            cache_volume_id: None,
            boot_volume_type: None,
            boot_volume_size_gb: None,
            cloud_init_requested: false,
            run_id: Some(String::from("run-1")),
            expires_at_unix_seconds: None,
        }
    }

    fn output() -> RemoteCommandOutput {
        RemoteCommandOutput {
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
            wrapper: mriya::sync::WrapperOutcome::WorkloadFinished,
        }
    }

    #[test]
    fn a_successful_run_with_a_written_manifest_returns_its_output() {
        let output = finish_recorded_run(Ok(output()), Ok(()));

        assert_eq!(output.expect("the output").exit_code, Some(0));
    }

    #[test]
    fn a_failed_run_is_reported_even_when_the_manifest_was_written() {
        let err = finish_recorded_run(
            Err(RunError::InvalidCompare {
                message: String::from("one arm"),
            }),
            Ok(()),
        )
        .expect_err("the run failure must surface");

        assert!(matches!(err, CliError::Run(_)), "{err:?}");
    }

    #[test]
    fn a_manifest_failure_is_reported_when_the_run_succeeded() {
        let err = finish_recorded_run(
            Ok(output()),
            Err(CliError::Manifest(String::from("disk full"))),
        )
        .expect_err("the manifest failure must surface");

        assert!(err.to_string().contains("disk full"), "{err}");
    }

    #[test]
    fn both_failures_are_reported_together() {
        let err = finish_recorded_run(
            Err(RunError::InvalidCompare {
                message: String::from("one arm"),
            }),
            Err(CliError::Manifest(String::from("disk full"))),
        )
        .expect_err("both failures must surface");

        assert!(err.to_string().contains("one arm"), "{err}");
        assert!(err.to_string().contains("disk full"), "{err}");
    }

    #[test]
    fn a_staging_failure_writes_a_failed_manifest() {
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let raw_path = dir.path().join("manifest.json");
        let path = camino::Utf8PathBuf::from_path_buf(raw_path).expect("a UTF-8 path");
        let mut manifest = RunManifest::new_at(
            "run-1",
            ManifestMode::Run,
            request(),
            String::from("2026-01-01T00:00:00Z"),
        );
        let err = ProvenanceError::MissingSource {
            path: camino::Utf8PathBuf::from("/missing"),
        };

        let cli_err = staging_failure(path.as_str(), &mut manifest, &err);

        assert!(matches!(cli_err, CliError::Provenance(_)), "{cli_err:?}");
        assert_eq!(manifest.outcome.status, RunStatus::Failed);
        assert!(path.exists(), "the failure record must be written");
    }
}
