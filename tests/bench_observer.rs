//! Behavioural tests for the benchmark observation seam.
//!
//! The seam's contract is asymmetric on purpose: an observer may see what
//! happened, and a run must not change because one is attached. These tests
//! drive `RunOrchestrator` through the real syncer with a scripted runner and a
//! scripted backend, so they assert the phases the orchestrator actually
//! reports rather than a mock's idea of them.

use std::{
    collections::VecDeque,
    ffi::{OsStr, OsString},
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
    TeardownFailure,
    TeardownStage,
    VolumeBackend,
    VolumeHandle,
    VolumeRequest,
    VolumeState,
    VolumeStatus,
    backend::BackendFuture,
    bench::{
        observe::{Observation, RecordedObservation, RecordingObserver, RunObserver},
        record::PhaseKind,
    },
    sync::{CommandOutput, CommandRunner, SyncError, Syncer},
};
use tempfile::TempDir;
use thiserror::Error;

/// Errors a scripted backend can produce.
#[derive(Clone, Debug, Error)]
enum ScriptedError {
    /// Raised when the scenario asked teardown to fail.
    #[error("scripted teardown failure")]
    Teardown,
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

impl VolumeBackend for ScriptedBackend {
    fn create_volume<'a>(
        &'a self,
        _request: &'a VolumeRequest,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        Box::pin(async {
            Ok(VolumeHandle {
                id: String::from("vol-123"),
                zone: String::from("zone"),
            })
        })
    }

    fn get_volume<'a>(
        &'a self,
        _zone: &'a str,
        _volume_id: &'a str,
    ) -> BackendFuture<'a, VolumeState, Self::Error> {
        Box::pin(async { Ok(volume_state()) })
    }

    fn wait_for_volume_status<'a>(
        &'a self,
        _zone: &'a str,
        _volume_id: &'a str,
        _status: VolumeStatus,
    ) -> BackendFuture<'a, VolumeState, Self::Error> {
        Box::pin(async { Ok(volume_state()) })
    }

    fn delete_volume<'a>(
        &'a self,
        _handle: &'a VolumeHandle,
    ) -> BackendFuture<'a, (), Self::Error> {
        Box::pin(async { Ok(()) })
    }

    fn attach_volume<'a>(
        &'a self,
        _handle: &'a InstanceHandle,
        _volume_id: &'a str,
    ) -> BackendFuture<'a, (), Self::Error> {
        Box::pin(async { Ok(()) })
    }

    fn detach_volume<'a>(
        &'a self,
        _handle: &'a InstanceHandle,
        _volume_id: &'a str,
    ) -> BackendFuture<'a, (), Self::Error> {
        Box::pin(async { Ok(()) })
    }

    fn teardown<'a>(
        &'a self,
        _handle: &'a InstanceHandle,
        _volume_id: Option<&'a str>,
    ) -> BackendFuture<'a, (), TeardownFailure<Self::Error>> {
        let fail = self.fail_teardown;
        Box::pin(async move {
            if fail {
                Err(TeardownFailure {
                    stage: TeardownStage::Destroying,
                    source: ScriptedError::Teardown,
                })
            } else {
                Ok(())
            }
        })
    }
}

/// An available volume state for the inert volume operations.
fn volume_state() -> VolumeState {
    VolumeState {
        id: String::from("vol-123"),
        zone: String::from("zone"),
        project_id: String::from("project"),
        status: VolumeStatus::Available,
        volume_type: String::from("sbs_5k"),
        storage_class: Some(String::from("sbs")),
        size_bytes: 10_000_000_000,
        references: Vec::new(),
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
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        let code = self
            .codes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front();
        let command = std::iter::once(OsStr::new(program))
            .chain(args.iter().map(OsString::as_os_str))
            .map(|part| part.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        Ok(CommandOutput {
            code,
            stdout: cache_script_stdout(&command).unwrap_or_default().to_owned(),
            stderr: String::new(),
        })
    }
}

/// Returns the status line the real cache scripts would print, when `command`
/// is one of them.
///
/// The mount and unmount verification is part of the run contract, so the
/// scripted runner answers those two scripts with a successful report rather
/// than empty output. Every other command sees no standard output.
fn cache_script_stdout(command: &str) -> Option<&'static str> {
    if command.contains("mount -o defaults") {
        return Some("MRIYA_CACHE_STATUS=verified DEVICE=/dev/sdb PATH=/mriya\n");
    }
    if command.contains("umount ") {
        return Some("MRIYA_CACHE_STATUS=unmounted PATH=/mriya\n");
    }
    None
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

/// Runs one attempt and returns its outcome with the observations it produced.
fn run_once(
    fixture: &Fixture,
    backend: ScriptedBackend,
    codes: impl IntoIterator<Item = i32>,
    volume_id: Option<&str>,
) -> (std::result::Result<(), String>, Arc<RecordingObserver>) {
    let Ok(syncer) = Syncer::new(fixture.config.clone(), ScriptedRunner::new(codes)) else {
        return (
            Err(String::from("a valid syncer")),
            Arc::new(RecordingObserver::default()),
        );
    };
    let observer = Arc::new(RecordingObserver::default());
    let orchestrator = RunOrchestrator::new(backend, syncer)
        .with_observer(Box::new(SharedObserver(observer.clone())));

    let Ok(runtime) = tokio::runtime::Runtime::new() else {
        return (Err(String::from("a runtime")), observer);
    };
    let Ok(request) = request(volume_id) else {
        return (Err(String::from("a valid instance request")), observer);
    };
    let result = runtime.block_on(async {
        orchestrator
            .execute(&request, &fixture.source, "cargo test")
            .await
    });
    let summary = result.map(|_| ()).map_err(|err| err.to_string());
    (summary, observer)
}

#[test]
fn a_complete_run_reports_every_phase_in_order() {
    let fixture = fixture().expect("a fixture");
    // rsync and the remote command each consume a scripted status.
    let (result, observer) = run_once(&fixture, ScriptedBackend::default(), [0, 0], None);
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
    // Mount, cache directories, rsync, the remote command, and unmount each
    // consume a status.
    let (result, observer) = run_once(
        &fixture,
        ScriptedBackend::default(),
        [0, 0, 0, 0, 0],
        Some("11111111-2222-3333-4444-555555555555"),
    );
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
        [0, 0],
        None,
    );
    assert!(result.is_err(), "the teardown failure must surface");

    let finished = observer
        .observations()
        .into_iter()
        .filter_map(|observation| match observation {
            RecordedObservation::Finished {
                phase, succeeded, ..
            } => Some((phase, succeeded)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(
        finished.contains(&(PhaseKind::Teardown, false)),
        "a failed teardown is reported as failed, not omitted: {finished:?}"
    );
}

#[test]
fn the_default_observer_changes_nothing_about_the_result() {
    let fixture = fixture().expect("a fixture");
    // The rsync call and the remote command each consume a scripted status.
    let syncer =
        Syncer::new(fixture.config.clone(), ScriptedRunner::new([0, 0])).expect("a syncer");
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
    // rsync succeeds, the pre-workload hook exits 1, and the workload would
    // succeed if it ran.
    let syncer =
        Syncer::new(fixture.config.clone(), ScriptedRunner::new([0, 1, 0])).expect("a syncer");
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

#[test]
fn every_run_error_explains_itself() {
    use mriya::RunError;

    let sync = SyncError::MissingSource {
        path: Utf8PathBuf::from("/missing"),
    };
    let cases: Vec<(RunError<ScriptedError>, &str)> = vec![
        (
            RunError::Provision(Box::new(ScriptedError::Teardown)),
            "failed to create instance",
        ),
        (
            RunError::Wait {
                message: String::from("not ready"),
                source: Box::new(ScriptedError::Teardown),
            },
            "did not become ready",
        ),
        (
            RunError::Provisioning {
                message: String::from("provisioning"),
                source: sync.clone(),
            },
            "did not complete",
        ),
        (
            RunError::ProvisioningTimeout {
                message: String::from("timed out"),
            },
            "did not complete",
        ),
        (
            RunError::Sync {
                message: String::from("sync"),
                source: sync.clone(),
            },
            "sync failed",
        ),
        (
            RunError::Remote {
                message: String::from("remote"),
                source: sync,
            },
            "remote command failed",
        ),
        (
            RunError::Teardown {
                message: String::from("destroy failed"),
                source: Box::new(ScriptedError::Teardown),
            },
            "failed to destroy instance",
        ),
    ];
    for (error, needle) in cases {
        assert!(error.to_string().contains(needle), "{error}");
    }
}
