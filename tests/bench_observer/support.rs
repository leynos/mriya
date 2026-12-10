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
pub(crate) enum ScriptedError {
    /// Raised when the scenario asked teardown to fail.
    #[error("scripted teardown failure")]
    Teardown,
}

/// A backend that succeeds at everything, for the happy-path scenarios.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ScriptedBackend {
    /// Whether teardown should fail.
    pub(crate) fail_teardown: bool,
}

/// Returns a scripted identifier and zone for the inert handles.
fn scripted_identity(id: &str) -> (String, String) { (id.to_owned(), String::from("zone")) }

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
            let (id, zone) = scripted_identity("srv-1");
            Ok(InstanceHandle {
                id,
                zone,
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
            let (id, zone) = scripted_identity("vol-123");
            Ok(VolumeHandle { id, zone })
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
pub(crate) fn volume_state() -> VolumeState {
    VolumeState {
        id: String::from("vol-123"),
        zone: String::from("zone"),
        project_id: String::from("project"),
        status: VolumeStatus::Available,
        volume_type: String::from("sbs_5k"),
        storage_class: Some(String::from("sbs")),
        size_bytes: 10_000_000_000,
        references: Some(Vec::new()),
    }
}

/// A command runner that returns scripted exit codes in order.
#[derive(Clone, Debug, Default)]
pub(crate) struct ScriptedRunner {
    /// Exit codes to hand out, oldest first.
    codes: Arc<Mutex<VecDeque<i32>>>,
}

impl ScriptedRunner {
    /// Creates a runner that returns `codes` in order.
    pub(crate) fn new(codes: impl IntoIterator<Item = i32>) -> Self {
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
pub(crate) fn cache_script_stdout(command: &str) -> Option<&'static str> {
    if command.contains("mount -o defaults") {
        return Some("MRIYA_CACHE_STATUS=verified DEVICE=/dev/sdb PATH=/mriya\n");
    }
    if command.contains("umount ") {
        return Some("MRIYA_CACHE_STATUS=unmounted PATH=/mriya\n");
    }
    None
}

/// A temporary workspace and the configuration a run needs.
pub(crate) struct Fixture {
    /// The directory synced to the remote.
    pub(crate) source: Utf8PathBuf,
    /// Keeps the temporary directory alive for the test's lifetime.
    _tmp: TempDir,
    /// The sync configuration under test.
    pub(crate) config: SyncConfig,
}

/// Builds a workspace containing one file, with a sync configuration that
/// reaches the scripted runner rather than a real host.
pub(crate) fn fixture() -> Result<Fixture> {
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
pub(crate) fn request(volume_id: Option<&str>) -> Result<InstanceRequest> {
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
pub(crate) struct SharedObserver(Arc<RecordingObserver>);

impl RunObserver for SharedObserver {
    fn observe(&self, observation: Observation<'_>) { self.0.observe(observation); }
}

/// One attempt's own result, before its observations are attached.
pub(crate) type AttemptResult = std::result::Result<(), mriya::RunError<ScriptedError>>;

/// One attempt's result paired with the observations it produced.
pub(crate) type RunOutcome = (AttemptResult, Arc<RecordingObserver>);

/// Builds the orchestrator for one attempt over the supplied observer.
pub(crate) fn orchestrator(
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
pub(crate) fn run_once(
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
pub(crate) fn finished_phases(observer: &RecordingObserver) -> Vec<(PhaseKind, bool)> {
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
