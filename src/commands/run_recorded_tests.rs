//! Production source-environment wiring for a recorded run.
//!
//! These tests drive [`super::run_recorded`] with the real staging and syncer
//! path, using scripted backend and runner doubles. The assertion is on the
//! command the syncer actually sends over SSH, so removing
//! `with_staged_source` from the production path makes the test fail.

use std::{
    net::{IpAddr, Ipv4Addr},
    sync::Arc,
};

use mriya::{
    AllocationScope,
    Backend,
    BootVolumePlan,
    BootVolumeType,
    Cancellation,
    CleanupReport,
    CompatibilityDefault,
    InstanceHandle,
    InstanceNetworking,
    InstanceRequest,
    ResourceLedger,
    RunGate,
    RunManifest,
    ScalewayBackendError,
    VolumeBackend,
    VolumeHandle,
    VolumeRequest,
    backend::BackendFuture,
    ownership::{Disposition, ResourceRef},
    provenance::{Clock, ClockError},
    sync::{SyncConfig, Syncer},
    test_support::ScriptedRunner,
};
use tempfile::TempDir;

use super::{RecordedRun, RunSetup, run_recorded};

/// A backend whose lifecycle is scripted and which never reaches a provider.
struct NoopBackend;

impl Backend for NoopBackend {
    type Error = ScalewayBackendError;

    fn preflight<'a>(
        &'a self,
        _request: &'a InstanceRequest,
    ) -> BackendFuture<'a, BootVolumePlan, Self::Error> {
        Box::pin(async {
            Ok(BootVolumePlan::new(
                BootVolumeType::Local,
                20_000_000_000,
                CompatibilityDefault::default(),
            ))
        })
    }

    fn create<'a>(
        &'a self,
        _request: &'a InstanceRequest,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
        Box::pin(async move {
            let handle = InstanceHandle {
                id: String::from("scripted-id"),
                zone: String::from("fr-par-1"),
                boot_volume: None,
                provisioned: None,
            };
            ledger
                .record(
                    ResourceRef::server(&handle.id, &handle.zone),
                    Disposition::Owned,
                )
                .map_err(|error| ScalewayBackendError::Validation(error.to_string()))?;
            Ok(handle)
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
        Box::pin(async { Ok(()) })
    }

    fn cleanup<'a>(
        &'a self,
        _ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, CleanupReport, mriya::CleanupFailure> {
        Box::pin(async { Ok(CleanupReport::default()) })
    }
}

impl VolumeBackend for NoopBackend {
    fn device_ref(&self, volume_id: &str) -> mriya::DeviceRef {
        mriya::DeviceRef::new(format!(
            "/dev/disk/by-id/scsi-0SCW_b_ssd_volume-{volume_id}"
        ))
    }

    fn create_volume<'a>(
        &'a self,
        _request: &'a VolumeRequest,
        _ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        Box::pin(async {
            Err(ScalewayBackendError::Validation(String::from(
                "unused in recorded run test",
            )))
        })
    }
}

/// A clock reporting one fixed timestamp.
struct FixedClock;

impl Clock for FixedClock {
    fn now_rfc3339(&self) -> String { String::from("2026-02-03T04:05:06Z") }

    fn now_unix_seconds(&self) -> Result<u64, ClockError> { Ok(1_700_000_000) }
}

/// The commit the scripted Git probe reports.
const COMMIT: &str = "abc123def456";

/// Builds the sync configuration the recorded run uses.
fn sync_config() -> SyncConfig {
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
        create_cache_directories: false,
    }
}

/// Queues the four Git answers one dirty-tree probe consumes.
fn queue_dirty_git_probe(runner: &ScriptedRunner) {
    runner.push_output(Some(0), format!("{COMMIT}\n"), "");
    runner.push_output(Some(0), " M src/main.rs\0", "");
    runner.push_output(Some(0), format!("{COMMIT}\n"), "");
    runner.push_output(Some(0), "", "");
}

/// Queues every runner response one recorded run consumes, in call order.
fn queue_recorded_run(runner: &ScriptedRunner) {
    // Two probes bracket the staged copy: before and after.
    queue_dirty_git_probe(runner);
    // The staged copy itself is an rsync call.
    runner.push_success();
    queue_dirty_git_probe(runner);
    // The authenticated readiness probe.
    runner.push_success();
    // The host probe returns readable facts.
    runner.push_output(
        Some(0),
        concat!(
            "cpu_model=Test CPU\ncpu_count=4\nkernel=6.1\narchitecture=x86_64\n",
            "memory_kb=1024\nutc_clock=2026-12-24T15:00:00Z\n"
        ),
        "",
    );
    // The exact transfer of the staged tree.
    runner.push_success();
    // The workload command itself.
    runner.push_output(Some(0), "ok\n", "");
}

/// Builds a request that creates no cache volume.
fn request() -> InstanceRequest {
    InstanceRequest::builder()
        .image_label("ubuntu")
        .instance_type("DEV1-S")
        .zone("fr-par-1")
        .project_id("project")
        .architecture("x86_64")
        .build()
        .expect("the request should build")
}

/// Reads a written manifest through a capability handle.
fn read_manifest(path: &camino::Utf8Path) -> RunManifest {
    let parent = path.parent().expect("the manifest has a parent");
    let name = path.file_name().expect("the manifest has a file name");
    let directory = cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .expect("the manifest directory should open");
    let text = directory
        .read_to_string(name)
        .expect("the manifest should be written");
    serde_json::from_str(&text).expect("the manifest should parse")
}

/// Returns the command text of the workload SSH invocation.
fn workload_command(runner: &ScriptedRunner) -> String {
    runner
        .invocations()
        .into_iter()
        .filter(|invocation| invocation.program == "ssh")
        .find_map(|invocation| {
            invocation
                .args
                .last()
                .map(|arg| arg.to_string_lossy().into_owned())
                .filter(|command| command.contains("echo ok"))
        })
        .expect("the workload SSH call should carry the remote command")
}

#[test]
fn run_recorded_exports_the_staged_source_identity_to_the_workload() {
    let source_directory = TempDir::new().expect("a source directory");
    let manifest_directory = TempDir::new().expect("a manifest directory");
    let manifest_path =
        camino::Utf8PathBuf::from_path_buf(manifest_directory.path().join("manifest.json"))
            .expect("a UTF-8 manifest path");
    let source = camino::Utf8PathBuf::from_path_buf(source_directory.path().to_path_buf())
        .expect("a UTF-8 source path");
    let runner = ScriptedRunner::new();
    queue_recorded_run(&runner);
    let syncer = Syncer::new(sync_config(), runner.clone()).expect("the syncer should build");
    let request = request();
    let initial_manifest = RunManifest::new_at(
        "run-1",
        mriya::ManifestMode::Run,
        mriya::RequestRecord::from_request(&request, |kind| kind.label().to_owned()),
        String::from("2026-02-03T04:05:06Z"),
    );
    let ledger = ResourceLedger::in_memory(AllocationScope::new("fr-par-1", "project"));
    let cancellation = Cancellation::never();
    let setup = RunSetup {
        backend: NoopBackend,
        syncer,
        request: &request,
        ledger: &ledger,
        cancellation: &cancellation,
        gate: RunGate::new(None, None),
        source: &source,
        remote_command: "echo ok",
        env: Arc::new(mockable::DefaultEnv),
        clock: &FixedClock,
    };
    let recorded = RecordedRun {
        manifest_path: manifest_path.as_str(),
        command: &[String::from("echo"), String::from("ok")],
        manifest: initial_manifest,
    };

    let exit_code = tokio::runtime::Runtime::new()
        .expect("a runtime")
        .block_on(run_recorded(setup, recorded))
        .expect("the recorded run should complete");

    assert_eq!(exit_code, 0);
    let manifest = read_manifest(&manifest_path);
    let identity = manifest.sources.first().expect("the staged source");
    assert_eq!(identity.commit.as_deref(), Some(COMMIT));
    assert_eq!(identity.git.as_ref().map(|git| git.dirty), Some(true));
    let digest = identity.tree_digest.clone();
    assert!(
        digest.starts_with("sha256:"),
        "the staged digest should be recorded: {digest}"
    );
    let host = manifest.host.as_ref().expect("the host record");
    assert_eq!(
        host.remote_utc_clock.as_deref(),
        Some("2026-12-24T15:00:00Z"),
        "the guest UTC clock must survive into the written manifest"
    );

    let command = workload_command(&runner);
    for expected in [
        format!("export MRIYA_SOURCE_COMMIT={COMMIT};"),
        String::from("export MRIYA_SOURCE_DIRTY=true;"),
        format!("export MRIYA_SOURCE_DIGEST='{digest}';"),
    ] {
        assert!(
            command.contains(&expected),
            "missing {expected} in the workload command: {command}"
        );
    }
}
