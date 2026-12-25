//! Behavioural tests for the benchmark observation seam.
//!
//! The seam's contract is asymmetric on purpose: an observer may see what
//! happened, and a run must not change because one is attached. These tests
//! drive `RunOrchestrator` through the real syncer with a scripted runner and a
//! scripted backend, so they assert the phases the orchestrator actually
//! reports rather than a mock's idea of them.

use std::{
    collections::VecDeque,
    ffi::OsString,
    net::{IpAddr, Ipv4Addr},
    sync::{Arc, Mutex},
};

use anyhow::{Context as _, Result};
use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};
use mriya::{
    Backend,
    InstanceHandle,
    InstanceNetworking,
    InstanceRequest,
    InstanceRequestBuilder,
    RunOrchestrator,
    SyncConfig,
    VolumeBackend,
    VolumeHandle,
    VolumeRequest,
    backend::BackendFuture,
    bench::{
        observe::{Observation, RecordedObservation, RecordingObserver, RunObserver},
        record::PhaseKind,
    },
    sync::{CommandOutput, CommandRunner, SyncError, Syncer},
};
use tempfile::TempDir;
use thiserror::Error;

#[path = "bench_observer/teardown.rs"]
mod teardown;

/// Errors a scripted backend can produce.
#[derive(Clone, Debug, Error)]
enum ScriptedError {
    /// Raised when the scenario asked teardown to fail.
    #[error("scripted teardown failure")]
    Teardown,
    /// Raised if a run test ever asks the backend to create a volume.
    #[error("scripted backend does not create volumes")]
    VolumeUnsupported,
}

/// A backend that succeeds at everything, for the happy-path scenarios.
#[derive(Clone, Copy, Debug, Default)]
struct ScriptedBackend {
    /// Whether teardown should fail.
    fail_teardown: bool,
}

impl Backend for ScriptedBackend {
    type Error = ScriptedError;

    fn preflight<'a>(
        &'a self,
        _request: &'a InstanceRequest,
    ) -> BackendFuture<'a, mriya::BootVolumePlan, Self::Error> {
        Box::pin(async {
            Ok(mriya::BootVolumePlan::new(
                mriya::BootVolumeType::Local,
                20_000_000_000,
                mriya::CompatibilityDefault::default(),
            ))
        })
    }

    fn create<'a>(
        &'a self,
        _request: &'a InstanceRequest,
    ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
        Box::pin(async {
            Ok(InstanceHandle {
                id: String::from("srv-1"),
                zone: String::from("zone"),
                boot_volume: None,
            })
        })
    }

    fn wait_for_ready<'a>(
        &'a self,
        _handle: &'a InstanceHandle,
    ) -> BackendFuture<'a, InstanceNetworking, Self::Error> {
        Box::pin(async {
            Ok(InstanceNetworking {
                public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                ssh_port: 22,
            })
        })
    }

    fn destroy(&self, _handle: InstanceHandle) -> BackendFuture<'_, (), Self::Error> {
        let fail = self.fail_teardown;
        Box::pin(async move {
            if fail {
                Err(ScriptedError::Teardown)
            } else {
                Ok(())
            }
        })
    }
}

/// A command runner that returns scripted exit codes in order.
#[derive(Clone, Debug, Default)]
struct ScriptedRunner {
    /// Exit codes to hand out, oldest first.
    codes: Arc<Mutex<VecDeque<i32>>>,
}

impl ScriptedRunner {
    /// Creates a runner that returns `codes` in order.
    fn new(codes: impl IntoIterator<Item = i32>) -> Self {
        Self {
            codes: Arc::new(Mutex::new(codes.into_iter().collect())),
        }
    }
}

impl CommandRunner for ScriptedRunner {
    fn run(&self, _program: &str, _args: &[OsString]) -> Result<CommandOutput, SyncError> {
        let code = self
            .codes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front();
        Ok(CommandOutput {
            code,
            stdout: String::new(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        })
    }
}

/// A temporary workspace and the configuration a run needs.
struct Fixture {
    /// The directory synced to the remote.
    source: Utf8PathBuf,
    /// Keeps the temporary directory alive for the test's lifetime.
    _tmp: TempDir,
    /// The sync configuration under test.
    config: SyncConfig,
}

/// Builds a workspace containing one file, with a sync configuration that
/// reaches the scripted runner rather than a real host.
fn fixture() -> Result<Fixture> {
    let tmp = TempDir::new().context("a temporary directory")?;
    let temporary = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf())
        .map_err(|path| anyhow::anyhow!("not a UTF-8 path: {}", path.display()))?;
    let directory = Dir::open_ambient_dir(&temporary, ambient_authority())
        .context("the temporary directory should open")?;
    directory
        .write("README.md", "hello\n")
        .context("the workspace file should write")?;
    let source = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf())
        .map_err(|path| anyhow::anyhow!("not a UTF-8 path: {}", path.display()))?;
    let config = SyncConfig {
        rsync_bin: String::from("rsync-stub"),
        ssh_bin: String::from("ssh-stub"),
        ssh_user: String::from("root"),
        remote_path: String::from("/tmp/project"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: true,
        create_cache_directories: true,
    };
    Ok(Fixture {
        source,
        _tmp: tmp,
        config,
    })
}

/// Builds the instance request the scenarios use.
fn request(volume_id: Option<&str>) -> Result<InstanceRequest> {
    InstanceRequestBuilder::new()
        .image_label("ubuntu")
        .instance_type("DEV1-S")
        .zone("fr-par-1")
        .project_id("project")
        .architecture("x86_64")
        .volume_id(volume_id.map(str::to_owned))
        .build()
        .context("a valid instance request")
}

/// Adapts an `Arc<RecordingObserver>` to the boxed observer the orchestrator
/// takes, so a test keeps its own handle to the recorded observations.
struct SharedObserver(Arc<RecordingObserver>);

impl RunObserver for SharedObserver {
    fn observe(&self, observation: Observation<'_>) { self.0.observe(observation); }
}

/// One attempt's own result, before its observations are attached.
type AttemptResult = std::result::Result<(), mriya::RunError<ScriptedError>>;

/// One attempt's result paired with the observations it produced.
type RunOutcome = (AttemptResult, Arc<RecordingObserver>);

/// Builds the orchestrator for one attempt over the supplied observer.
fn orchestrator(
    fixture: &Fixture,
    backend: ScriptedBackend,
    codes: impl IntoIterator<Item = i32>,
    observer: Arc<RecordingObserver>,
) -> Result<RunOrchestrator<ScriptedBackend, ScriptedRunner>> {
    let syncer = Syncer::new(fixture.config.clone(), ScriptedRunner::new(codes))
        .context("a valid syncer")?;
    Ok(RunOrchestrator::new(backend, syncer).with_observer(Box::new(SharedObserver(observer))))
}

/// Runs one attempt and returns its outcome with the observations it produced.
fn run_once(
    fixture: &Fixture,
    backend: ScriptedBackend,
    codes: impl IntoIterator<Item = i32>,
    volume_id: Option<&str>,
) -> Result<RunOutcome> {
    let observer = Arc::new(RecordingObserver::default());
    let orchestrator = orchestrator(fixture, backend, codes, Arc::clone(&observer))?;

    let runtime = tokio::runtime::Runtime::new().context("a runtime")?;
    let request = request(volume_id).context("a valid instance request")?;
    let result = runtime.block_on(async {
        orchestrator
            .execute(&request, &fixture.source, "cargo test")
            .await
    });
    Ok((result.map(|_| ()), observer))
}

/// Returns every finished phase with its success flag, in reporting order.
fn finished_phases(observer: &RecordingObserver) -> Vec<(PhaseKind, bool)> {
    observer
        .observations()
        .into_iter()
        .filter_map(|observation| match observation {
            RecordedObservation::Finished {
                phase, succeeded, ..
            } => Some((phase, succeeded)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_complete_run_reports_every_phase_in_order() {
    let fixture = fixture().expect("a fixture");
    // The authenticated readiness probe, rsync, and the remote command each
    // consume a scripted status. The probe belongs to the Bootstrap phase, so
    // it must not add a phase of its own.
    let (result, observer) = run_once(&fixture, ScriptedBackend::default(), [0, 0, 0], None)
        .expect("the run fixture should build");
    result.expect("the run should succeed");

    assert_eq!(
        observer.phases(),
        vec![
            PhaseKind::Allocate,
            PhaseKind::Bootstrap,
            PhaseKind::Sync,
            PhaseKind::RemoteExecution,
            PhaseKind::Teardown,
        ],
        "each phase is reported exactly once, in execution order"
    );
}

#[test]
fn a_mounted_cache_is_reported_as_the_cache_restore_phase() {
    let fixture = fixture().expect("a fixture");
    // The readiness probe, mount, rsync, and remote command each consume a
    // status.
    let (result, observer) = run_once(
        &fixture,
        ScriptedBackend::default(),
        [0, 0, 0, 0],
        Some("vol-1"),
    )
    .expect("the run fixture should build");
    result.expect("the run should succeed");

    assert!(
        observer.phases().contains(&PhaseKind::CacheRestore),
        "a mounted volume is its own phase: {:?}",
        observer.phases()
    );
}

#[test]
fn a_failed_teardown_is_reported_as_a_failed_phase() {
    let fixture = fixture().expect("a fixture");
    let (result, observer) = run_once(
        &fixture,
        ScriptedBackend {
            fail_teardown: true,
        },
        [0, 0, 0],
        None,
    )
    .expect("the run fixture should build");
    assert!(result.is_err(), "the teardown failure must surface");

    let finished = finished_phases(&observer);
    assert!(
        finished.contains(&(PhaseKind::Teardown, false)),
        "a failed teardown is reported as failed, not omitted: {finished:?}"
    );
}

#[test]
fn the_default_observer_changes_nothing_about_the_result() {
    let fixture = fixture().expect("a fixture");
    // The readiness probe, the rsync call, and the remote command each consume
    // a scripted status.
    let syncer =
        Syncer::new(fixture.config.clone(), ScriptedRunner::new([0, 0, 0])).expect("a syncer");
    let orchestrator = RunOrchestrator::new(ScriptedBackend::default(), syncer);

    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let request = request(None).expect("a valid instance request");
    let result = runtime
        .block_on(async {
            orchestrator
                .execute(&request, &fixture.source, "cargo test")
                .await
        })
        .expect("the run should succeed");
    assert_eq!(result.exit_code, Some(0));
}

#[test]
fn a_hook_that_exits_non_zero_fails_the_run() {
    let fixture = fixture().expect("a fixture");
    // The readiness probe succeeds, rsync succeeds, the pre-workload hook exits
    // 1, and the workload would succeed if it ran.
    let syncer =
        Syncer::new(fixture.config.clone(), ScriptedRunner::new([0, 0, 1, 0])).expect("a syncer");
    let orchestrator =
        RunOrchestrator::new(ScriptedBackend::default(), syncer).with_pre_workload_command("probe");

    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let request = request(None).expect("a valid instance request");
    let result = runtime.block_on(async {
        orchestrator
            .execute(&request, &fixture.source, "cargo test")
            .await
    });
    assert!(
        result.is_err(),
        "a hook that exits non-zero must not be treated as a measurement"
    );
}

/// A command runner whose output for a named program carries a fixed flag.
///
/// The other calls, the readiness probe and rsync, succeed with no output, so
/// only the hook call returns the chosen output.
#[derive(Clone, Debug)]
struct TruncatedOutputRunner {
    /// Program whose call returns the supplied output.
    program: String,
    /// Output returned for that program.
    output: CommandOutput,
}

impl CommandRunner for TruncatedOutputRunner {
    fn run(&self, program: &str, _args: &[OsString]) -> Result<CommandOutput, SyncError> {
        if program == self.program {
            return Ok(self.output.clone());
        }
        Ok(CommandOutput {
            code: Some(0),
            ..CommandOutput::default()
        })
    }
}

/// A pre-workload hook capture that was truncated is carried on the observed
/// run so a complete-output consumer can reject it.
#[test]
fn a_truncated_pre_hook_capture_is_reported_on_the_observed_run() {
    let fixture = fixture().expect("a fixture");
    let runner = TruncatedOutputRunner {
        program: String::from("ssh-stub"),
        output: CommandOutput {
            code: Some(0),
            stdout: String::from("tail"),
            stdout_truncated: true,
            ..CommandOutput::default()
        },
    };
    let syncer = Syncer::new(fixture.config.clone(), runner).expect("a syncer");
    let orchestrator =
        RunOrchestrator::new(ScriptedBackend::default(), syncer).with_pre_workload_command("probe");

    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let request = request(None).expect("a valid instance request");
    let observed = runtime
        .block_on(async {
            orchestrator
                .execute_observed(&request, &fixture.source, "cargo test")
                .await
        })
        .expect("a hook that exits 0 still completes the run");

    assert_eq!(observed.pre_stdout.as_deref(), Some("tail"));
    assert!(
        observed.pre_stdout_truncated,
        "the truncation flag must reach the complete-output consumer"
    );
}

impl VolumeBackend for ScriptedBackend {
    fn create_volume<'a>(
        &'a self,
        _request: &'a VolumeRequest,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        Box::pin(async { Err(ScriptedError::VolumeUnsupported) })
    }

    fn detach_volume<'a>(
        &'a self,
        _handle: &'a InstanceHandle,
        _volume_id: &'a str,
    ) -> BackendFuture<'a, (), Self::Error> {
        Box::pin(async { Ok(()) })
    }
}
