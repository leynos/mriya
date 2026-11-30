//! The `mriya run` command.

use std::{io, sync::Arc};

use mriya::{
    ManifestMode,
    RequestRecord,
    RunInputs,
    RunManifest,
    RunOrchestrator,
    RunRecorder,
    RunStatus,
    SourceEnvironment,
    StderrReporter,
    provenance::stage_working_tree,
};

use super::{build_backend_and_request, build_syncer, current_directory, run_gate, write_manifest};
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
    let source = current_directory()?;
    validate_command_args(&args.command)?;
    let remote_command = render_remote_command(&args.command);

    let Some(manifest_path) = args.manifest.as_deref() else {
        let orchestrator = RunOrchestrator::new(backend, syncer)
            .with_reporter(Arc::new(StderrReporter::new(io::stderr())))
            .with_gate(run_gate(&request));
        let inputs = RunInputs {
            request: &request,
            source: &source,
            remote_command: &remote_command,
            staged: false,
        };
        let output = orchestrator.execute(&inputs).await?;
        return output.exit_code.ok_or(CliError::MissingExitCode);
    };

    let run_id = request
        .run_id
        .clone()
        .unwrap_or_else(mriya::provenance::run_id);
    let mut manifest = RunManifest::new(
        run_id,
        ManifestMode::Run,
        RequestRecord::from_request(&request),
    );
    let staged = match stage_working_tree(&source, &syncer) {
        Ok(staged) => staged,
        Err(err) => return Err(staging_failure(manifest_path, &mut manifest, &err)),
    };
    let staged_root = staged.root().to_path_buf();
    manifest.sources.push(staged.identity().clone());
    let recorded_syncer =
        syncer.with_source_environment(SourceEnvironment::from_identity(staged.identity()));

    let orchestrator = RunOrchestrator::new(backend, recorded_syncer)
        .with_reporter(Arc::new(StderrReporter::new(io::stderr())))
        .with_gate(run_gate(&request));
    let inputs = RunInputs {
        request: &request,
        source: &staged_root,
        remote_command: &remote_command,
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
    manifest.set_outcome(
        RunStatus::Failed,
        None,
        Some(String::from("source staging failed")),
    );
    match write_manifest(manifest_path, manifest) {
        Ok(()) => CliError::Provenance(err.to_string()),
        Err(manifest_err) => CliError::Manifest(format!(
            "{err}; additionally, the manifest could not be written: {manifest_err}"
        )),
    }
}
