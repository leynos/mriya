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
    provenance::stage_working_tree,
    sync::{ProcessCommandRunner, SyncConfig, Syncer},
};
use rstest::fixture;
use tempfile::TempDir;
use thiserror::Error;

use super::test_doubles::{CountingBackend, RecordingRunner};
use crate::test_constants::DEFAULT_INSTANCE_TYPE;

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
#[derive(Clone, Debug)]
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

/// Runs the comparison described by `context`.
pub fn run_comparison(context: &mut CompareContext) -> Result<(), CompareTestError> {
    let arms = staged_arms(&context.sources, &context.sync_config)?;
    context.runner.mark_workload(&context.command);

    let syncer = Syncer::new(context.sync_config.clone(), context.runner.clone())
        .map_err(|err| CompareTestError::Message(format!("could not build the syncer: {err}")))?;
    let mut orchestrator = RunOrchestrator::new(context.backend.clone(), syncer);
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
    let mut manifest = RunManifest::new(
        "compare-1",
        ManifestMode::Compare,
        RequestRecord::from_request(&context.request, |kind| kind.label().to_owned()),
    );
    manifest.sources = arms
        .iter()
        .map(|arm| {
            let mut identity = arm.source.identity().clone();
            identity.arm = Some(arm.name.clone());
            identity
        })
        .collect();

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
