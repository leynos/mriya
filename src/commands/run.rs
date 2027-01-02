//! The `mriya run` command.
//!
//! [`exec_run`] is the composition root: it supplies the production seams and
//! hands the cancellation channel the binary installed its signal handlers on
//! to the run. [`prepare_run`] builds the request, manifest and bounded syncer
//! without performing any side effect beyond recording a failure, and
//! [`dispatch_run`] opens the journal-backed ledger and hands the prepared run
//! to the orchestrator.

use std::sync::Arc;

use camino::Utf8PathBuf;
use mriya::{
    AllocationScope,
    Cancellation,
    InstanceRequest,
    ManifestMode,
    RunGate,
    RunManifest,
    ScalewayBackend,
    Syncer,
    sync::DeadlineCommandRunner,
};

#[cfg(test)]
use super::manifest::start_manifest;
#[cfg(test)]
use super::run_execution::{finish_recorded_run, staging_failure, with_staged_source};
use super::{
    CacheInputs,
    CliSeams,
    RequestSeams,
    SetupRecord,
    build_backend_and_request_with,
    build_syncer_from_config,
    record_manifest_cache,
    record_manifest_request,
    report_pending_journals,
    resolve_command_deadline,
    resolve_request_deadline,
    run_execution::{RecordedRun, RunSetup, run_recorded, run_unrecorded},
};
#[cfg(test)]
use crate::test_backdoors::{run_fake_outcome, select_fake_outcome};
use crate::{
    CliError,
    cli::RunCommand,
    cli_args::{render_remote_command, validate_command_args},
};

/// Runs the `run` subcommand.
///
/// In a unit-test build only, a fake outcome selected from the environment
/// short-circuits the command so tests can assert exit codes and streamed
/// output without cloud access. That branch is compiled out of every other
/// build; no Cargo feature or profile can enable it.
///
/// For example, with no fake outcome selected the command is prepared and
/// dispatched through the production seams, whose exit status becomes the
/// process status.
pub(crate) async fn exec_run(
    command: RunCommand,
    cancellation: &Cancellation,
) -> Result<i32, CliError> {
    #[cfg(test)]
    {
        if let Some(outcome) = select_fake_outcome(&mockable::DefaultEnv) {
            let mut stdout = std::io::stdout();
            let mut stderr = std::io::stderr();
            return run_fake_outcome(&command, outcome, &mut stdout, &mut stderr);
        }
    }

    run_command_with(command, &CliSeams::production(cancellation.clone())).await
}

/// Runs the command workflow with its external dependencies supplied.
///
/// The manifest exists before any fallible setup, so a configuration, backend,
/// lifetime or sync failure still leaves a partial failure record when
/// `--manifest` was supplied. The original CLI diagnostic is returned
/// unchanged; a manifest-write failure is reported alongside it.
///
/// For example, a remote command exiting 7 yields 7, so the caller can pass
/// the remote status straight through as the process exit code.
///
/// # Errors
///
/// Returns the first failure from request construction, sync configuration,
/// the remote command, or teardown.
pub(crate) async fn run_command_with(
    args: RunCommand,
    seams: &CliSeams<'_>,
) -> Result<i32, CliError> {
    let prepared = prepare_run(args, seams)?;
    dispatch_run(prepared, seams).await
}

/// The backend, request, syncer and gate a prepared run dispatches with.
pub(super) struct PreparedRun {
    /// The backend adapter.
    backend: ScalewayBackend,
    /// The request that will create the instance.
    request: InstanceRequest,
    /// The syncer bounded by the declared lifetime.
    syncer: Syncer<DeadlineCommandRunner>,
    /// The gate bounding the run and carrying its cancellation flag.
    gate: RunGate,
    /// The workspace to send.
    source: Utf8PathBuf,
    /// The rendered remote command.
    remote_command: String,
    /// The command the manifest records.
    command: Vec<String>,
    /// Path the manifest is written to, when one was requested.
    manifest_path: Option<String>,
    /// The manifest to update, when one was requested.
    manifest: Option<RunManifest>,
}

impl PreparedRun {
    /// Returns the gate deadline the prepared run uses.
    #[cfg(test)]
    pub(super) const fn gate_deadline(&self) -> Option<std::time::Instant> { self.gate.deadline() }

    /// Returns the command deadline the prepared syncer uses.
    #[cfg(test)]
    pub(super) const fn command_deadline(&self) -> Option<std::time::Instant> {
        self.syncer.command_deadline()
    }
}

/// Builds the request, manifest and bounded syncer for one run.
///
/// Every fallible setup step records a safe failure outcome in the manifest
/// when one was requested, then returns the original CLI diagnostic.
pub(super) fn prepare_run(args: RunCommand, seams: &CliSeams<'_>) -> Result<PreparedRun, CliError> {
    let mut setup = SetupRecord::start(
        args.manifest.clone(),
        ManifestMode::Run,
        seams.clock,
        seams.run_ids,
    );
    let (backend, request) = build_run_request(&args.overrides, seams, &mut setup)?;
    let request_deadline = resolve_request_deadline(&request, seams.clock)
        .map_err(|err| setup.fail(err, seams.clock))?;
    let command_deadline = resolve_command_deadline(request_deadline, seams.clock)
        .map_err(|err| setup.fail(err, seams.clock))?;
    let sync_config = seams
        .config
        .sync()
        .map_err(|err| setup.fail(err, seams.clock))?;
    let syncer = build_syncer_from_config(sync_config, command_deadline, seams.signals.scope())
        .map_err(|err| setup.fail(err, seams.clock))?;
    if let Some(active) = setup.manifest_mut() {
        record_manifest_cache(
            active,
            &CacheInputs {
                request: &request,
                backend: &backend,
                syncer: &syncer,
                command: &args.command,
            },
        );
    }
    // The manifest exists before the command and source are validated, so a
    // rejected command or an unknown working directory still leaves a failure
    // record rather than no record at all.
    let source = validate_command_args(&args.command)
        .and_then(|()| seams.config.current_directory())
        .map_err(|err| setup.fail_cli(err, seams.clock))?;
    let remote_command = render_remote_command(&args.command);
    let gate = RunGate::new(syncer.command_deadline(), Some(seams.signals.clone()))
        .with_shared_monotonic_clock(Arc::clone(&seams.monotonic));
    let (manifest_path, manifest) = setup.into_parts();
    Ok(PreparedRun {
        backend,
        request,
        syncer,
        gate,
        source,
        remote_command,
        command: args.command,
        manifest_path,
        manifest,
    })
}

/// Loads configuration and builds the backend and request, recording failures.
fn build_run_request(
    overrides: &crate::cli::RunOverrides,
    seams: &CliSeams<'_>,
    setup: &mut SetupRecord,
) -> Result<(ScalewayBackend, InstanceRequest), CliError> {
    let scaleway_config = seams
        .config
        .scaleway()
        .map_err(|err| setup.fail(err, seams.clock))?;
    let (backend, request) = build_backend_and_request_with(
        &scaleway_config,
        overrides,
        &RequestSeams {
            env: seams.env.as_ref(),
            clock: seams.clock,
            run_ids: seams.run_ids,
        },
    )
    .map_err(|err| setup.fail(err, seams.clock))?;
    if let Some(active) = setup.manifest_mut() {
        record_manifest_request(active, &request, &backend);
    }
    Ok((backend, request))
}

/// Hands a prepared run to the orchestrator, recording a manifest when asked.
async fn dispatch_run(prepared: PreparedRun, seams: &CliSeams<'_>) -> Result<i32, CliError> {
    let PreparedRun {
        backend,
        request,
        syncer,
        gate,
        source,
        remote_command,
        command,
        manifest_path,
        manifest,
    } = prepared;
    report_pending_journals(seams.env.as_ref());
    let ledger = crate::cli_state::open_ledger(
        AllocationScope::new(request.zone.clone(), request.project_id.clone()),
        seams.env.as_ref(),
    )?;
    let setup = RunSetup {
        backend,
        syncer,
        request: &request,
        ledger: &ledger,
        cancellation: &seams.signals,
        gate,
        source: &source,
        remote_command: &remote_command,
        env: Arc::clone(&seams.env),
        clock: seams.clock,
    };
    match (manifest_path, manifest) {
        (Some(path), Some(recorded)) => {
            let manifest_run = RecordedRun {
                manifest_path: path.as_str(),
                command: &command,
                manifest: recorded,
            };
            run_recorded(setup, manifest_run).await
        }
        _ => run_unrecorded(setup).await,
    }
}

/// The command, clock and identifier source a run manifest is created with.
#[cfg(test)]
struct ManifestInputs<'a> {
    /// The command the manifest records.
    command: Vec<String>,
    /// Clock supplying the creation timestamp.
    clock: &'a dyn mriya::provenance::Clock,
    /// Source of a run identifier when the request carries none.
    run_ids: &'a dyn mriya::provenance::RunIdSource,
}

/// Builds a manifest whose request facts are already recorded.
///
/// The caller keeps it so a failure before provisioning still has somewhere to
/// record its outcome.
#[cfg(test)]
fn manifest_for(
    request: &mriya::InstanceRequest,
    backend: &mriya::ScalewayBackend,
    syncer: &mriya::sync::Syncer<mriya::sync::DeadlineCommandRunner>,
    inputs: &ManifestInputs<'_>,
) -> RunManifest {
    let run_id = request
        .run_id
        .clone()
        .unwrap_or_else(|| inputs.run_ids.next_run_id());
    let mut manifest = start_manifest(ManifestMode::Run, inputs.clock, inputs.run_ids);
    manifest.run_id = run_id;
    record_manifest_request(&mut manifest, request, backend);
    record_manifest_cache(
        &mut manifest,
        &CacheInputs {
            request,
            backend,
            syncer,
            command: &inputs.command,
        },
    );
    manifest
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "run_recorded_tests.rs"]
mod recorded_tests;
