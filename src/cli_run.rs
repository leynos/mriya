//! The real `mriya run` pipeline after CLI parsing and fake dispatch.
//!
//! This module validates the command arguments and prepares the collection
//! destination before provisioning, runs the owned lifecycle with the run's
//! journal-backed ledger and cancellation view, prints the collection summary,
//! and writes the run manifest atomically on every resolved path. The workload
//! exit status stays the CLI's exit status whenever teardown succeeded, even
//! if collection or manifest writing failed.

use std::{
    io::{self, Write as _},
    sync::{Arc, Mutex},
    time::SystemTime,
};

use camino::{Utf8Path, Utf8PathBuf};
use mriya::{
    AllocationScope,
    Backend,
    Cancellation,
    CollectionReporter,
    InstanceRequest,
    RunOrchestrator,
    ScalewayBackendError,
    StderrReporter,
    StreamingCommandRunner,
    SyncConfig,
    Syncer,
    VolumeBackend,
    bench::observe::{Observation, RecordedObservation, RecordingObserver, RunObserver},
    collect::{
        CollectionReport,
        CollectionRequest,
        MANIFEST_SCHEMA_VERSION,
        MRIYA_VERSION,
        ManifestOutcome,
        RunManifest,
        is_timed_out,
        phase_timings,
        render_collection_summary,
        teardown_outcome,
        unix_millis,
        write_manifest,
    },
    ownership::ResourceLedger,
    sync::CommandRunner,
};

use crate::{
    CliError,
    cli::RunCommand,
    cli_args::{
        build_collection_request,
        collection_policy,
        command_with_timeout,
        render_remote_command,
        validate_command_args,
    },
    cli_commands::{build_backend_and_request, report_pending_journals, report_warnings},
    cli_state,
};

/// Shares the recording observer with the orchestrator's boxed observer.
struct SharedObserver {
    /// The shared observer that receives every observation.
    observer: Arc<RecordingObserver>,
}

impl RunObserver for SharedObserver {
    fn observe(&self, observation: Observation<'_>) { self.observer.observe(observation); }
}

/// Stores the single collection report the orchestrator delivers.
#[derive(Debug, Default)]
struct StoredCollectionReporter {
    /// The report delivered by [`CollectionReporter::collection_finished`].
    report: Mutex<Option<CollectionReport>>,
}

impl StoredCollectionReporter {
    /// Takes the stored report, leaving `None`.
    fn take(&self) -> Option<CollectionReport> {
        self.report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }
}

impl CollectionReporter for StoredCollectionReporter {
    fn collection_finished(&self, report: &CollectionReport) {
        *self
            .report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(report.clone());
    }
}

/// The manifest facts a finished run produced.
struct RunFacts {
    /// How the run ended.
    outcome: ManifestOutcome,
    /// The workload exit status, when one was observed.
    exit_status: Option<i32>,
    /// The error text reported for the run, when it failed.
    error: Option<String>,
}

/// The post-run values needed to print the summary and write the manifest.
struct RunCompletion<'a> {
    /// The parsed run command.
    args: RunCommand,
    /// The command line sent over SSH, including any timeout wrapper.
    rendered_command: &'a str,
    /// Wall-clock start of the run.
    started_at: SystemTime,
    /// Wall-clock end of the run.
    ended_at: SystemTime,
    /// Phase observations recorded during the run.
    observations: &'a [RecordedObservation],
    /// The manifest facts the run produced.
    facts: RunFacts,
    /// The collection report, when collection ran.
    report: Option<CollectionReport>,
    /// The prepared collection destination, when manifest writing applies.
    destination: Option<&'a Utf8Path>,
}

/// The inputs of one owned run, grouped so the lifecycle call stays within
/// the repository's argument budget.
struct RunRequest<'a> {
    /// The instance request to provision.
    request: &'a InstanceRequest,
    /// The run's journal-backed ownership ledger.
    ledger: &'a ResourceLedger,
    /// The validated command line sent over SSH.
    remote_command: &'a str,
    /// Cancellation view shared with the signal listener.
    cancellation: &'a Cancellation,
}

/// The backend, request, and syncer a prepared run executes with.
///
/// Grouping the three construction products keeps the prepared entry point
/// within the repository's argument budget and gives a test a single place to
/// substitute its doubles while the CLI pipeline stays unchanged.
struct PreparedRun<B, R: CommandRunner> {
    /// Backend that provisions and cleans up the instance.
    backend: B,
    /// Instance request the backend provisions.
    request: InstanceRequest,
    /// Syncer used for transfers, remote commands, and collection.
    syncer: Syncer<R>,
}

/// Runs the validated `mriya run` command and returns the process exit code.
///
/// # Errors
///
/// Returns the first failure from request construction, validation, sync
/// configuration, the remote run, or the exit-status check. Collection and
/// manifest failures are reported on stderr and never replace the run's exit
/// status.
pub(crate) async fn execute_run(
    args: RunCommand,
    cancellation: &Cancellation,
) -> Result<i32, CliError> {
    let (backend, request) = build_backend_and_request(&args)?;

    let sync_config =
        SyncConfig::load_without_cli_args().map_err(|err| CliError::Config(err.to_string()))?;
    let syncer = Syncer::new(
        sync_config,
        StreamingCommandRunner::new(cancellation.scope()),
    )
    .map_err(|err| CliError::Sync(err.to_string()))?;

    execute_prepared_run(
        args,
        cancellation,
        PreparedRun {
            backend,
            request,
            syncer,
        },
    )
    .await
}

/// Runs the CLI pipeline with a prepared backend, request, and syncer.
///
/// This is the real `mriya run` pipeline after construction, separated from
/// [`execute_run`] so a test can drive the same validation, journal, summary
/// printing, and manifest writing with a local backend and runner.
///
/// # Errors
///
/// Returns the first failure from validation, journal setup, the remote run,
/// or the exit-status check. Collection and manifest failures are reported on
/// stderr and never replace the run's exit status.
async fn execute_prepared_run<B, R>(
    args: RunCommand,
    cancellation: &Cancellation,
    prepared: PreparedRun<B, R>,
) -> Result<i32, CliError>
where
    B: Backend<Error = ScalewayBackendError> + VolumeBackend,
    R: CommandRunner,
{
    let PreparedRun {
        backend,
        request,
        syncer,
    } = prepared;

    let cwd = std::env::current_dir().map_err(|err| CliError::Config(err.to_string()))?;
    let source = Utf8PathBuf::from_path_buf(cwd)
        .map_err(|path| CliError::Config(path.display().to_string()))?;

    validate_command_args(&args.command)?;
    let collection = build_collection_request(&args.collect, args.collect_to.as_deref())?;

    report_pending_journals();
    let ledger = cli_state::open_ledger(
        AllocationScope::new(request.zone.clone(), request.project_id.clone()),
        &mockable::DefaultEnv,
    )?;

    let remote_command = render_remote_command(&command_with_timeout(&args.command, args.timeout));
    let observer = Arc::new(RecordingObserver::default());
    let collection_reporter = Arc::new(StoredCollectionReporter::default());
    let mut orchestrator = RunOrchestrator::new(backend, syncer)
        .with_reporter(Arc::new(StderrReporter::new(io::stderr())))
        .with_observer(Box::new(SharedObserver {
            observer: Arc::clone(&observer),
        }));
    if let Some(collection_request) = collection.as_ref() {
        let reporter: Arc<dyn CollectionReporter> = collection_reporter.clone();
        orchestrator = orchestrator.with_collection_policy(
            collection_request.clone(),
            collection_policy(args.collect_digest_timeout),
            reporter,
        );
    }

    let user_request = RunRequest {
        request: &request,
        ledger: &ledger,
        remote_command: &remote_command,
        cancellation,
    };
    let started_at = SystemTime::now();
    let (result, facts) = run_owned(&orchestrator, &source, &user_request).await;
    let ended_at = SystemTime::now();
    let observations = observer.observations();
    let report = collection_reporter.take();
    finish_run(RunCompletion {
        args,
        rendered_command: &remote_command,
        started_at,
        ended_at,
        observations: &observations,
        facts,
        report,
        destination: collection.as_ref().map(CollectionRequest::destination),
    });
    result
}

/// Prints the collection summary and writes the manifest when configured.
fn finish_run(completion: RunCompletion<'_>) {
    let RunCompletion {
        args,
        rendered_command,
        started_at,
        ended_at,
        observations,
        facts,
        report,
        destination,
    } = completion;
    if let Some(collected) = report.as_ref() {
        let summary = render_collection_summary(collected);
        if !summary.is_empty() {
            writeln!(io::stderr(), "{summary}").ok();
        }
    }
    let Some(manifest_destination) = destination else {
        return;
    };
    let command = args.command;
    let timeout_seconds = args.timeout;
    let manifest = RunManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        mriya_version: String::from(MRIYA_VERSION),
        command,
        rendered_command: String::from(rendered_command),
        timeout_seconds,
        started_at_unix_ms: unix_millis(started_at),
        ended_at_unix_ms: unix_millis(ended_at),
        phases: phase_timings(observations),
        outcome: facts.outcome,
        exit_status: facts.exit_status,
        timed_out: is_timed_out(timeout_seconds, facts.exit_status),
        error: facts.error,
        teardown: teardown_outcome(observations),
        collection: report,
    };
    if let Err(error) = write_manifest(manifest_destination, &manifest) {
        writeln!(io::stderr(), "warning: {error}").ok();
    }
}

/// Runs the owned lifecycle once and records the manifest facts it produced.
async fn run_owned<B, R>(
    orchestrator: &RunOrchestrator<B, R>,
    source: &Utf8Path,
    request: &RunRequest<'_>,
) -> (Result<i32, CliError>, RunFacts)
where
    B: Backend<Error = ScalewayBackendError> + VolumeBackend,
    R: CommandRunner,
{
    let inputs = mriya::run::RunInputs {
        request: request.request,
        ledger: request.ledger,
        source: source.into(),
        remote_command: request.remote_command,
        cancellation: request.cancellation,
    };
    match orchestrator.execute_owned(inputs).await {
        Ok(outcome) => {
            report_warnings(&outcome.warnings);
            success_result(outcome.output.exit_code)
        }
        Err(error) => {
            let exit_status = error.exit_code();
            let cli_error = CliError::Run {
                error: Box::new(error),
            };
            let facts = RunFacts {
                outcome: ManifestOutcome::Error,
                exit_status,
                error: Some(cli_error.to_string()),
            };
            (Err(cli_error), facts)
        }
    }
}

/// Builds the result and manifest facts for a run whose teardown succeeded.
fn success_result(exit_status: Option<i32>) -> (Result<i32, CliError>, RunFacts) {
    exit_status.map_or_else(
        || {
            let cli_error = CliError::MissingExitCode;
            let facts = RunFacts {
                outcome: ManifestOutcome::Error,
                exit_status: None,
                error: Some(cli_error.to_string()),
            };
            (Err(cli_error), facts)
        },
        |code| {
            (
                Ok(code),
                RunFacts {
                    outcome: ManifestOutcome::Completed,
                    exit_status: Some(code),
                    error: None,
                },
            )
        },
    )
}

#[cfg(test)]
#[path = "cli_run_tests.rs"]
mod tests;
