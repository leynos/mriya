//! Shared fixtures for the paired-comparison behaviour suite.

use std::{io::Write as _, sync::Arc};

use camino::Utf8PathBuf;
use mriya::{
    InstanceRequest,
    InstanceRequestBuilder,
    ManifestMode,
    PairedArm,
    PairedRequest,
    RequestRecord,
    RunManifest,
    RunOrchestrator,
    RunRecorder,
    provenance::{Clock, ClockError, stage_working_tree},
    sync::{ProcessCommandRunner, SyncConfig, Syncer},
};
use rstest::fixture;
use tempfile::TempDir;
use thiserror::Error;

use super::test_doubles::{CountingBackend, RecordingRunner};
use crate::test_constants::DEFAULT_INSTANCE_TYPE;

/// Fixed Unix second the comparison scenarios read from their clock.
pub const COMPARE_NOW_UNIX: u64 = 1_700_000_000;

/// A clock that always reports [`COMPARE_NOW_UNIX`].
struct CompareClock;

impl Clock for CompareClock {
    fn now_rfc3339(&self) -> String { String::from("2023-11-14T22:13:20Z") }

    fn now_unix_seconds(&self) -> Result<u64, ClockError> { Ok(COMPARE_NOW_UNIX) }
}

/// The fixed clock every comparison scenario uses unless it asks otherwise.
static COMPARE_CLOCK: CompareClock = CompareClock;

/// A clock that cannot be read, proving a comparison fails closed.
pub struct UnreadableClock;

impl Clock for UnreadableClock {
    fn now_rfc3339(&self) -> String { String::from("2023-11-14T22:13:20Z") }

    fn now_unix_seconds(&self) -> Result<u64, ClockError> {
        Err(ClockError::new("clock unreadable"))
    }
}

/// The clock that cannot be read, for the fail-closed scenario.
pub static UNREADABLE_CLOCK: UnreadableClock = UnreadableClock;

/// One working tree a comparison arm stages from.
#[derive(Clone, Debug)]
pub struct ArmSource {
    /// Arm name.
    pub name: String,
    /// Source directory, kept alive for the scenario.
    pub directory: Arc<TempDir>,
}

/// What the comparison returned.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CompareOutcome {
    /// A completed comparison with this exit code.
    Exit(i32),
    /// A lifecycle failure.
    Failure(String),
}

/// Mutable state one comparison scenario accumulates.
#[derive(Clone)]
pub struct CompareContext {
    /// Backend that counts lifecycle calls.
    pub backend: CountingBackend,
    /// Runner that records commands.
    pub runner: RecordingRunner,
    /// Sync configuration used to stage and execute.
    pub sync_config: SyncConfig,
    /// The instance request the comparison submits.
    pub request: InstanceRequest,
    /// The command the `when` step supplies.
    pub command: String,
    /// Number of alternating pairs.
    pub pairs: u32,
    /// The working trees the arms stage from.
    pub sources: Arc<Vec<ArmSource>>,
    /// The comparison's outcome.
    pub outcome: Option<CompareOutcome>,
    /// The recorded manifest.
    pub manifest: Option<RunManifest>,
    /// Whether the scenario cancels the run before provisioning.
    pub cancel_before_run: bool,
    /// Whether the scenario cancels after the remote directory is created.
    pub cancel_on_directory: bool,
    /// Cancel after this many workload invocations, when set.
    pub cancel_after_workload: Option<usize>,
    /// Wall-clock source the orchestrator reads for expiry decisions.
    pub clock: &'static dyn Clock,
}

impl std::fmt::Debug for CompareContext {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CompareContext")
            .field("backend", &self.backend)
            .field("runner", &self.runner)
            .field("sync_config", &self.sync_config)
            .field("request", &self.request)
            .field("command", &self.command)
            .field("pairs", &self.pairs)
            .field("sources", &self.sources)
            .field("outcome", &self.outcome)
            .field("manifest", &self.manifest)
            .field("cancel_before_run", &self.cancel_before_run)
            .field("cancel_on_directory", &self.cancel_on_directory)
            .field("cancel_after_workload", &self.cancel_after_workload)
            .field("clock", &"<injected>")
            .finish()
    }
}

/// Result type the fixture returns.
pub type CompareContextResult = Result<CompareContext, CompareTestError>;

/// Setup failure in the comparison suite.
#[derive(Clone, Debug, Error)]
pub enum CompareTestError {
    /// A message describing why setup failed.
    #[error("{0}")]
    Message(String),
}

/// Step failure type for the comparison scenarios.
#[derive(Debug, Error)]
pub enum StepError {
    /// Fixture setup failed.
    #[error(transparent)]
    Setup(#[from] CompareTestError),
    /// An assertion failed.
    #[error("assertion failed: {0}")]
    Assertion(String),
}

#[fixture]
pub fn compare_context_result() -> CompareContextResult {
    Ok(CompareContext {
        backend: CountingBackend::new(),
        runner: RecordingRunner::new(),
        sync_config: sync_config(),
        request: request()?,
        command: String::from("echo ok"),
        pairs: 5,
        sources: Arc::new(arm_sources()?),
        outcome: None,
        manifest: None,
        cancel_before_run: false,
        cancel_on_directory: false,
        cancel_after_workload: None,
        clock: &COMPARE_CLOCK,
    })
}

/// A validated sync configuration pointed at a local temp path.
pub fn sync_config() -> SyncConfig {
    SyncConfig {
        rsync_bin: String::from("rsync"),
        ssh_bin: String::from("ssh"),
        ssh_user: String::from("ubuntu"),
        remote_path: String::from("/remote/path"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: false,
        create_cache_directories: true,
    }
}

/// The instance request every comparison uses.
pub fn request() -> Result<InstanceRequest, CompareTestError> {
    InstanceRequestBuilder::new()
        .image_label("ubuntu")
        .instance_type(DEFAULT_INSTANCE_TYPE)
        .zone("fr-par-1")
        .project_id("project")
        .architecture("x86_64")
        .build()
        .map_err(|err| CompareTestError::Message(format!("the comparison request: {err}")))
}

/// Creates the two working trees every comparison stages from.
fn arm_sources() -> Result<Vec<ArmSource>, CompareTestError> {
    [
        ("baseline", "baseline contents\n"),
        ("candidate", "candidate contents\n"),
    ]
    .into_iter()
    .map(|(name, contents)| {
        let directory = TempDir::new().map_err(|err| {
            CompareTestError::Message(format!("a comparison source directory: {err}"))
        })?;
        let path = camino::Utf8Path::from_path(directory.path()).ok_or_else(|| {
            CompareTestError::Message(format!(
                "a comparison source path is not UTF-8: {}",
                directory.path().display()
            ))
        })?;
        let source = cap_std::fs_utf8::Dir::open_ambient_dir(path, cap_std::ambient_authority())
            .map_err(|err| {
                CompareTestError::Message(format!("the comparison source directory: {err}"))
            })?;
        let mut file = source.create("value.txt").map_err(|err| {
            CompareTestError::Message(format!("the comparison source file: {err}"))
        })?;
        file.write_all(contents.as_bytes()).map_err(|err| {
            CompareTestError::Message(format!("the comparison source contents: {err}"))
        })?;
        Ok(ArmSource {
            name: String::from(name),
            directory: Arc::new(directory),
        })
    })
    .collect()
}

/// Stages one arm per source, in declaration order.
pub fn staged_arms(
    sources: &[ArmSource],
    config: &SyncConfig,
) -> Result<Vec<PairedArm>, CompareTestError> {
    let syncer = Syncer::new(config.clone(), ProcessCommandRunner).map_err(|err| {
        CompareTestError::Message(format!("could not build the staging syncer: {err}"))
    })?;
    sources
        .iter()
        .map(|source| {
            let path = Utf8PathBuf::from_path_buf(source.directory.path().to_path_buf()).map_err(
                |rejected| {
                    CompareTestError::Message(format!(
                        "source path is not UTF-8: {}",
                        rejected.display()
                    ))
                },
            )?;
            let staged = stage_working_tree(&path, &syncer).map_err(|err| {
                CompareTestError::Message(format!("could not stage {}: {err}", source.name))
            })?;
            Ok(PairedArm {
                name: source.name.clone(),
                source: staged,
            })
        })
        .collect()
}

/// Installs the scenario's cancellation gate on the orchestrator.
fn with_cancellation(
    context: &CompareContext,
    mut orchestrator: RunOrchestrator<CountingBackend, RecordingRunner>,
) -> RunOrchestrator<CountingBackend, RecordingRunner> {
    let cancellation = mriya::Cancellation::new();
    if context.cancel_before_run {
        cancellation.cancel();
        orchestrator =
            orchestrator.with_gate(mriya::RunGate::new(None, Some(cancellation.clone())));
    } else if context.cancel_on_directory {
        context.runner.cancel_on_directory(cancellation.clone());
        orchestrator = orchestrator.with_gate(mriya::RunGate::new(None, Some(cancellation)));
    } else if let Some(at) = context.cancel_after_workload {
        context
            .runner
            .cancel_after_workload(at, cancellation.clone());
        orchestrator = orchestrator.with_gate(mriya::RunGate::new(None, Some(cancellation)));
    }
    orchestrator
}

/// Builds the orchestrator with the resolved deadline and cancellation gate.
fn comparison_orchestrator(
    context: &CompareContext,
) -> Result<RunOrchestrator<CountingBackend, RecordingRunner>, CompareTestError> {
    let resolved_deadline = mriya::request_deadline(&context.request, context.clock);
    let syncer = Syncer::new(context.sync_config.clone(), context.runner.clone())
        .map_err(|err| CompareTestError::Message(format!("could not build the syncer: {err}")))?;
    let bounded_syncer = match &resolved_deadline {
        Ok(Some(deadline)) => syncer.with_command_deadline(*deadline),
        _ => syncer,
    };
    let mut orchestrator =
        RunOrchestrator::new(context.backend.clone(), bounded_syncer).with_clock(context.clock);
    if let Ok(deadline) = resolved_deadline {
        orchestrator = orchestrator.with_request_deadline(deadline);
    }
    Ok(with_cancellation(context, orchestrator))
}

/// Builds the manifest recording every arm's source identity.
fn comparison_manifest(context: &CompareContext, arms: &[PairedArm]) -> RunManifest {
    let mut manifest = RunManifest::new_at(
        "compare-1",
        ManifestMode::Compare,
        RequestRecord::from_request(&context.request, |kind| kind.label().to_owned()),
        String::from("2026-01-01T00:00:00Z"),
    );
    manifest.sources = arms
        .iter()
        .map(|arm| {
            let mut identity = arm.source.identity().clone();
            identity.arm = Some(arm.name.clone());
            identity
        })
        .collect();
    manifest
}

/// Runs the comparison described by `context`.
pub fn run_comparison(context: &mut CompareContext) -> Result<(), CompareTestError> {
    let arms = staged_arms(&context.sources, &context.sync_config)?;
    context.runner.mark_workload(&context.command);
    let orchestrator = comparison_orchestrator(context)?;
    let mut manifest = comparison_manifest(context, &arms);
    let runtime = tokio::runtime::Runtime::new()
        .map_err(|err| CompareTestError::Message(format!("could not start the runtime: {err}")))?;
    let command_vector = context
        .command
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let outcome = {
        let mut recorder = RunRecorder::new(&mut manifest, command_vector);
        match runtime.block_on(orchestrator.execute_paired(
            &PairedRequest {
                request: &context.request,
                arms: &arms,
                remote_command: &context.command,
                pairs: context.pairs,
            },
            &mut recorder,
        )) {
            Ok(result) => CompareOutcome::Exit(result.exit_code),
            Err(err) => CompareOutcome::Failure(err.to_string()),
        }
    };
    drop(arms);

    context.outcome = Some(outcome);
    context.manifest = Some(manifest);
    Ok(())
}

/// Returns the workload payloads in execution order.
pub fn workload_payloads(context: &CompareContext) -> Vec<String> {
    context
        .runner
        .invocations()
        .into_iter()
        .filter(|invocation| invocation.program == context.sync_config.ssh_bin)
        .filter_map(|invocation| {
            invocation
                .args
                .last()
                .map(|arg| arg.to_string_lossy().into_owned())
        })
        .filter(|payload| payload.contains(&context.command))
        .collect()
}

/// Returns the arm name a payload ran in, or `None` when it names neither.
pub fn arm_of(payload: &str, remote_path: &str) -> Option<String> {
    if payload.contains(&format!("{remote_path}/baseline")) {
        Some(String::from("baseline"))
    } else if payload.contains(&format!("{remote_path}/candidate")) {
        Some(String::from("candidate"))
    } else {
        None
    }
}
