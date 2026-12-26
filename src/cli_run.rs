//! The real `mriya run` pipeline after CLI parsing and fake dispatch.
//!
//! This module validates the command arguments and prepares the collection
//! destination before provisioning, runs the split lifecycle
//! (`execute_phases` followed by `teardown_observed`), prints the collection
//! summary, and writes the run manifest atomically on every resolved path.
//! The workload exit status stays the CLI's exit status whenever teardown
//! succeeded, even if collection or manifest writing failed.

use std::{
    io::{self, Write as _},
    sync::{Arc, Mutex},
    time::SystemTime,
};

use camino::{Utf8Path, Utf8PathBuf};
use mriya::{
    CollectionReporter,
    InstanceRequest,
    ObservedRun,
    RunError,
    RunOrchestrator,
    ScalewayBackend,
    ScalewayBackendError,
    StderrReporter,
    StreamingCommandRunner,
    SyncConfig,
    Syncer,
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
};

use crate::{
    CliError,
    build_backend_and_request,
    cli::RunCommand,
    cli_args::{
        build_collection_request,
        command_with_timeout,
        render_remote_command,
        validate_command_args,
    },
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

/// Runs the validated `mriya run` command and returns the process exit code.
///
/// # Errors
///
/// Returns the first failure from request construction, validation, sync
/// configuration, the remote run, teardown, or the exit-status check.
/// Collection and manifest failures are reported on stderr and never replace
/// the run's exit status.
pub(crate) async fn execute_run(args: RunCommand) -> Result<i32, CliError> {
    let (backend, request) = build_backend_and_request(&args)?;

    let sync_config =
        SyncConfig::load_without_cli_args().map_err(|err| CliError::Config(err.to_string()))?;
    let syncer = Syncer::new(sync_config, StreamingCommandRunner::default())
        .map_err(|err| CliError::Sync(err.to_string()))?;

    let cwd = std::env::current_dir().map_err(|err| CliError::Config(err.to_string()))?;
    let source = Utf8PathBuf::from_path_buf(cwd)
        .map_err(|path| CliError::Config(path.display().to_string()))?;

    validate_command_args(&args.command)?;
    let collection = build_collection_request(&args.collect, args.collect_to.as_deref())?;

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
        orchestrator = orchestrator.with_collection(collection_request.clone(), reporter);
    }

    let started_at = SystemTime::now();
    let (result, facts) = run_and_teardown(&orchestrator, &request, &source, &remote_command).await;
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

/// Runs the phases and then tears down a successful instance separately.
///
/// Splitting teardown from phase execution keeps the workload outcome when
/// teardown fails, so the manifest still records the exit status. Teardown
/// failure still takes precedence in the returned error.
async fn run_and_teardown(
    orchestrator: &RunOrchestrator<ScalewayBackend, StreamingCommandRunner>,
    request: &InstanceRequest,
    source: &Utf8Path,
    remote_command: &str,
) -> (Result<i32, CliError>, RunFacts) {
    match orchestrator
        .execute_phases(request, source, remote_command)
        .await
    {
        Ok((handle, observed)) => {
            let exit_status = observed.output.exit_code;
            match orchestrator.teardown_observed(handle).await {
                Ok(()) => success_result(exit_status),
                Err(error) => teardown_failure_result(error, observed, exit_status),
            }
        }
        Err(error) => {
            let exit_status = error.exit_code();
            let cli_error = CliError::Run(error);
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
    match exit_status {
        Some(code) => (
            Ok(code),
            RunFacts {
                outcome: ManifestOutcome::Completed,
                exit_status: Some(code),
                error: None,
            },
        ),
        None => {
            let cli_error = CliError::MissingExitCode;
            let facts = RunFacts {
                outcome: ManifestOutcome::Error,
                exit_status: None,
                error: Some(cli_error.to_string()),
            };
            (Err(cli_error), facts)
        }
    }
}

/// Builds the result and manifest facts when teardown failed after a workload.
fn teardown_failure_result(
    error: RunError<ScalewayBackendError>,
    observed: ObservedRun,
    exit_status: Option<i32>,
) -> (Result<i32, CliError>, RunFacts) {
    let cli_error = match error {
        RunError::Teardown { source, .. } => CliError::Run(RunError::Teardown {
            completed: Some(Box::new(observed)),
            source,
        }),
        other => CliError::Run(other),
    };
    let facts = RunFacts {
        outcome: ManifestOutcome::Error,
        exit_status,
        error: Some(cli_error.to_string()),
    };
    (Err(cli_error), facts)
}
