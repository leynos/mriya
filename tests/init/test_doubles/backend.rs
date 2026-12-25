//! Backend port implementation for the scripted init double.
//!
//! Split from the state and failure-fixture half so both files stay within
//! the repository's module-size budget.

use std::net::{IpAddr, Ipv4Addr};

use mriya::{
    Backend,
    BootVolumePlan,
    BootVolumeType,
    CompatibilityDefault,
    InstanceHandle,
    InstanceNetworking,
    InstanceRequest,
    ProjectKeyStatus,
    backend::BackendFuture,
};

use super::{FailureMode, OperationSpec, ScriptedVolumeBackend, ScriptedVolumeBackendError};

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
    ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
        let recorded = request.clone();
        self.run_operation(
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
        )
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

    fn destroy(&self, handle: InstanceHandle) -> BackendFuture<'_, (), Self::Error> {
        self.run_operation(
            OperationSpec {
                context: "destroy",
                failure_mode: FailureMode::Destroy,
                error: ScriptedVolumeBackendError::Destroy,
            },
            move |state| {
                state.destroy_calls += 1;
                state.destroyed_ids.push(handle.id);
            },
            || (),
        )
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
}
