//! Paused-runtime tests for the cloud-init poll's Tokio clock and sleep.
//!
//! Tokio's paused runtime advances its clock only when every task is waiting on
//! a timer, so the wait's own deadline and poll interval can be driven in zero
//! real time. That makes the timeout ordering testable: a probe that succeeds
//! at the deadline is accepted, while a probe that fails at the deadline
//! reports the provisioning timeout.

use std::{
    net::{IpAddr, Ipv4Addr},
    time::Duration,
};

use thiserror::Error;

use crate::{
    backend::{Backend, BackendFuture, InstanceHandle, InstanceNetworking, InstanceRequest},
    boot_volume::{BootVolumePlan, BootVolumeType, CompatibilityDefault},
    cancel::Cancellation,
    cleanup::{CleanupFailure, CleanupReport},
    ownership::ResourceLedger,
    run::{RunError, RunOrchestrator},
    sync::{SyncConfig, Syncer},
    test_support::ScriptedRunner,
    volume::{DeviceRef, VolumeBackend, VolumeHandle, VolumeRequest},
};

/// Error type for the backend double; the cloud-init wait never calls it.
#[derive(Debug, Error)]
#[error("unused in the cloud-init test")]
pub(super) struct UnusedBackendError;

/// Backend double whose methods are never reached by `wait_for_cloud_init`.
pub(super) struct UnusedBackend;

impl Backend for UnusedBackend {
    type Error = UnusedBackendError;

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
        _ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
        Box::pin(async {
            Ok(InstanceHandle {
                id: String::from("unused"),
                zone: String::from("fr-par-1"),
                boot_volume: None,
                provisioned: None,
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
        Box::pin(async { Ok(()) })
    }

    fn cleanup<'a>(
        &'a self,
        _ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, CleanupReport, CleanupFailure> {
        Box::pin(async { Ok(CleanupReport::default()) })
    }
}

impl VolumeBackend for UnusedBackend {
    fn device_ref(&self, volume_id: &str) -> DeviceRef {
        DeviceRef::new(format!("/dev/disk/by-id/unused-{volume_id}"))
    }

    fn create_volume<'a>(
        &'a self,
        _request: &'a VolumeRequest,
        _ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        Box::pin(async { Err(UnusedBackendError) })
    }
}

/// Sync configuration the poll's remote probe runs under.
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

/// Networking the probe is addressed to; the scripted runner ignores it.
fn networking() -> InstanceNetworking {
    InstanceNetworking {
        public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        ssh_port: 22,
    }
}

/// Builds an orchestrator whose cloud-init poll runs on a short interval.
fn orchestrator(
    runner: &ScriptedRunner,
    interval: Duration,
    timeout: Duration,
) -> RunOrchestrator<UnusedBackend, ScriptedRunner> {
    let syncer = Syncer::new(sync_config(), runner.clone()).expect("the config should validate");
    RunOrchestrator::new(UnusedBackend, syncer)
        .with_cloud_init_poll_interval(interval)
        .with_cloud_init_wait_timeout(timeout)
}

#[tokio::test(start_paused = true)]
async fn a_failed_poll_at_the_deadline_reports_the_provisioning_timeout() {
    let runner = ScriptedRunner::new();
    for _ in 0..6 {
        runner.push_exit_code(1);
    }
    let orchestrator = orchestrator(&runner, Duration::from_secs(1), Duration::from_secs(5));
    let started = tokio::time::Instant::now();

    let result = orchestrator
        .wait_for_cloud_init(&networking(), &Cancellation::never())
        .await;

    assert!(
        matches!(
            result,
            Err(super::StepFailure::Error(
                RunError::ProvisioningTimeout { .. }
            ))
        ),
        "expected a provisioning timeout"
    );
    assert!(
        started.elapsed() >= Duration::from_secs(5),
        "the paused clock must advance to the five-second deadline"
    );
    assert_eq!(
        runner.invocations().len(),
        6,
        "the poll must run at the start, after every interval, and once more at the deadline"
    );
}

#[tokio::test(start_paused = true)]
async fn a_poll_that_succeeds_at_the_deadline_is_accepted() {
    let runner = ScriptedRunner::new();
    for _ in 0..5 {
        runner.push_exit_code(1);
    }
    runner.push_success();
    let orchestrator = orchestrator(&runner, Duration::from_secs(1), Duration::from_secs(5));

    let result = orchestrator
        .wait_for_cloud_init(&networking(), &Cancellation::never())
        .await;

    assert!(
        matches!(result, Ok(())),
        "a marker at the deadline must count as finished"
    );
}
