//! Tests for the default controlled backend methods.

use std::net::{IpAddr, Ipv4Addr};

use super::*;
use crate::{boot_volume::BootVolumePlan, cleanup::CleanupReport, ownership::AllocationScope};

/// A minimal backend that implements only the required methods, exercising
/// the default controlled readiness and bounded cleanup implementations.
#[derive(Clone, Copy, Debug)]
struct MinimalBackend;

impl Backend for MinimalBackend {
    type Error = BackendError;

    fn preflight<'a>(
        &'a self,
        _request: &'a InstanceRequest,
    ) -> BackendFuture<'a, BootVolumePlan, Self::Error> {
        Box::pin(async {
            Ok(BootVolumePlan::new(
                crate::boot_volume::BootVolumeType::Local,
                10_000_000_000,
                crate::boot_volume::CompatibilityDefault::default(),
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
                id: String::from("srv"),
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
        Box::pin(async { Ok(()) })
    }

    fn cleanup<'a>(
        &'a self,
        _ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, CleanupReport, CleanupFailure> {
        Box::pin(async {
            Ok(CleanupReport {
                removed: vec![crate::ownership::ResourceRef::server("srv", "zone")],
                ..CleanupReport::default()
            })
        })
    }
}

#[tokio::test]
async fn default_controlled_wait_wraps_the_plain_readiness_result() {
    let backend = MinimalBackend;
    let control = RunControl::new();
    let handle = InstanceHandle {
        id: String::from("srv"),
        zone: String::from("zone"),
        boot_volume: None,
    };

    let outcome = backend
        .wait_for_ready_controlled(&handle, Duration::from_millis(1), &control)
        .await
        .expect("the default wait delegates");

    assert_eq!(
        outcome,
        ReadinessWait::Ready(InstanceNetworking {
            public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            ssh_port: 22,
        })
    );
}

#[tokio::test]
async fn default_bounded_cleanup_delegates_and_ignores_the_deadline() {
    let backend = MinimalBackend;
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "project"));
    let deadline = Instant::now() + Duration::from_secs(5);

    let report = backend
        .cleanup_until(&ledger, Some(deadline))
        .await
        .expect("cleanup delegates");

    assert_eq!(report.removed.len(), 1);
}

#[test]
fn backend_error_display_names_the_missing_field() {
    let error = BackendError::Validation(String::from("zone"));
    assert!(error.to_string().contains("zone"));
}
