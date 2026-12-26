//! The fake backend's `Backend` and `VolumeBackend` implementations.
//!
//! Kept apart from the scripted state so each file stays inside the module size
//! budget; the state and its accessors remain in the parent module.

use std::net::{IpAddr, Ipv4Addr};

use mriya::{
    Backend,
    BootVolumePlan,
    BootVolumeType,
    CleanupFailure,
    CleanupReport,
    CompatibilityDefault,
    DeviceRef,
    InstanceHandle,
    InstanceNetworking,
    InstanceRequest,
    ProjectKeyStatus,
    ResourceKind,
    ResourceLedger,
    VolumeBackend,
    VolumeHandle,
    VolumeRequest,
    backend::BackendFuture,
};

use super::*;

impl Backend for ScriptedVolumeBackend {
    type Error = ScriptedVolumeBackendError;

    /// Reports a fixed local plan. The init scenarios care about ordering and
    /// failure classification, not storage details, so one plan serves them
    /// all; the backend's own tests assert resolution.
    fn preflight<'a>(
        &'a self,
        request: &'a InstanceRequest,
    ) -> BackendFuture<'a, BootVolumePlan, Self::Error> {
        let recorded = request.clone();
        self.run_operation(
            OperationSpec {
                context: "preflight",
                failure_mode: FailureMode::Preflight,
                error: ScriptedVolumeBackendError::Preflight,
            },
            move |state| {
                state.preflight_calls += 1;
                state.preflight_request = Some(recorded);
            },
            || {
                BootVolumePlan::new(
                    BootVolumeType::Local,
                    20_000_000_000,
                    CompatibilityDefault::default(),
                )
            },
        )
    }

    fn create<'a>(
        &'a self,
        request: &'a InstanceRequest,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
        let recorded = request.clone();
        let future = self.run_operation(
            OperationSpec {
                context: "create",
                failure_mode: FailureMode::Provision,
                error: ScriptedVolumeBackendError::Provision,
            },
            move |state| {
                state.instance_creates += 1;
                state.created_request = Some(recorded);
            },
            || InstanceHandle {
                id: String::from("instance-123"),
                zone: String::from("test-zone"),
                boot_volume: None,
            },
        );
        Box::pin(async move {
            let handle = future.await?;
            ledger
                .record(
                    mriya::ResourceRef::server(&handle.id, &handle.zone),
                    mriya::Disposition::Owned,
                )
                .map_err(|error| ScriptedVolumeBackendError::Ledger(error.to_string()))?;
            ledger
                .record(
                    mriya::ResourceRef::instance_volume("vol-root", &handle.zone),
                    mriya::Disposition::Owned,
                )
                .map_err(|error| ScriptedVolumeBackendError::Ledger(error.to_string()))?;
            Ok(handle)
        })
    }

    fn wait_for_ready<'a>(
        &'a self,
        _handle: &'a InstanceHandle,
    ) -> BackendFuture<'a, InstanceNetworking, Self::Error> {
        Box::pin(async move {
            let delay = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .wait_delay;
            if let Some(pause) = delay {
                // The caller drives a paused clock, so this models TCP time
                // without slowing the suite.
                tokio::time::sleep(pause).await;
            }
            self.run_operation(
                OperationSpec {
                    context: "wait_for_ready",
                    failure_mode: FailureMode::Wait,
                    error: ScriptedVolumeBackendError::Wait,
                },
                |_| {},
                || InstanceNetworking {
                    public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                    ssh_port: 22,
                },
            )
            .await
        })
    }

    fn destroy(&self, _handle: InstanceHandle) -> BackendFuture<'_, (), Self::Error> {
        // The init workflow tears the helper down through ownership-aware
        // cleanup, which deletes from the ledger and records the counters
        // `destroy_calls` and `destroyed_ids` itself. The handle-based path is
        // not reached, so simulating a failure here would be dead code.
        Box::pin(async { Ok(()) })
    }

    fn project_ssh_key_status<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BackendFuture<'a, ProjectKeyStatus, Self::Error> {
        let target_project = project_id.to_owned();
        Box::pin(async move {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.status_calls += 1;
            state.status_project = Some(target_project);
            Ok(state
                .status
                .clone()
                .unwrap_or(ProjectKeyStatus::Present { count: 1 }))
        })
    }

    fn cleanup<'a>(
        &'a self,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, CleanupReport, CleanupFailure> {
        let entries = ledger.entries();
        let result = self
            .state
            .lock()
            .map_err(|err| {
                ScriptedVolumeBackendError::Lock(format!("lock poisoned in cleanup: {err}"))
            })
            .and_then(|mut state| {
                state.events.push("cleanup");
                state.cleanup_calls += 1;
                // Ownership-aware cleanup detaches preserved volumes before it
                // deletes any owned server, so the order is observable even in
                // the fake.
                state.events.push("detach_volume");
                if state.failures.contains(FailureMode::Cleanup) {
                    return Err(ScriptedVolumeBackendError::Cleanup);
                }
                state.events.push("destroy");
                state.destroy_calls += 1;
                state.destroyed_ids.extend(
                    entries
                        .iter()
                        .filter(|entry| {
                            entry.is_deletable() && entry.resource.kind() == ResourceKind::Server
                        })
                        .map(|entry| entry.resource.id().to_owned()),
                );
                if state.failures.contains(FailureMode::Destroy) {
                    return Err(ScriptedVolumeBackendError::Destroy);
                }
                // The disposition the orchestrator recorded decides what
                // cleanup may remove: the promoted cache survives, everything
                // else is owned and deleted. The report returned to the trait
                // consumer must carry the same outcome the recorded state
                // shows, or the orchestrator's view and the test's view
                // disagree about what cleanup verified.
                let removed: Vec<mriya::ResourceRef> = entries
                    .iter()
                    .filter(|entry| entry.is_deletable())
                    .map(|entry| entry.resource.clone())
                    .collect();
                let preserved: Vec<mriya::ResourceRef> = entries
                    .iter()
                    .filter(|entry| !entry.is_deletable())
                    .map(|entry| entry.resource.clone())
                    .collect();
                state.removed = removed
                    .iter()
                    .map(|resource| resource.id().to_owned())
                    .collect();
                state.preserved = preserved
                    .iter()
                    .map(|resource| resource.id().to_owned())
                    .collect();
                Ok(CleanupReport {
                    removed,
                    preserved,
                    warnings: Vec::new(),
                })
            });
        Box::pin(async move {
            result.map_err(|error| {
                let mut failure = CleanupFailure::new();
                failure.add_cause(error.to_string());
                failure
            })
        })
    }
}

impl VolumeBackend for ScriptedVolumeBackend {
    fn device_ref(&self, volume_id: &str) -> DeviceRef {
        DeviceRef::new(format!("/dev/disk/by-id/scsi-0SCW_BSSD_{volume_id}"))
    }

    fn create_volume<'a>(
        &'a self,
        _request: &'a VolumeRequest,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        let future = self.run_operation(
            OperationSpec {
                context: "create_volume",
                failure_mode: FailureMode::CreateVolume,
                error: ScriptedVolumeBackendError::VolumeCreate,
            },
            |state| {
                state.create_volume_calls += 1;
            },
            || VolumeHandle {
                id: String::from("vol-123"),
                zone: String::from("test-zone"),
            },
        );
        Box::pin(async move {
            let handle = future.await?;
            handle
                .record_owned(ledger)
                .map_err(|error| ScriptedVolumeBackendError::Ledger(error.to_string()))?;
            Ok(handle)
        })
    }
}
