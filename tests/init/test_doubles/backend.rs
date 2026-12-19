//! [`Backend`] implementation for the scripted init backend.

use std::net::{IpAddr, Ipv4Addr};

use mriya::{
    Backend,
    BootVolumePlan,
    BootVolumeType,
    CompatibilityDefault,
    InstanceHandle,
    InstanceNetworking,
    InstanceRequest,
    backend::BackendFuture,
};

use super::{
    FailureMode,
    LifecycleEvent,
    OperationHooks,
    OperationSpec,
    ScriptedVolumeBackend,
    ScriptedVolumeBackendError,
    State,
};

/// A fixed local plan; the init scenarios care about ordering and failure
/// classification, not storage details.
fn scripted_plan() -> BootVolumePlan {
    BootVolumePlan::new(
        BootVolumeType::Local,
        10_000_000_000,
        CompatibilityDefault::default(),
    )
}

impl Backend for ScriptedVolumeBackend {
    type Error = ScriptedVolumeBackendError;

    fn preflight<'a>(
        &'a self,
        _request: &'a InstanceRequest,
    ) -> BackendFuture<'a, BootVolumePlan, Self::Error> {
        self.run_operation(
            OperationSpec {
                context: "preflight",
                failure_mode: FailureMode::Preflight,
                error: ScriptedVolumeBackendError::Preflight,
            },
            OperationHooks {
                on_attempt: |state: &mut State| {
                    state.preflight_calls += 1;
                },
                on_success: |_: &mut State| {},
            },
            scripted_plan,
        )
    }

    fn create<'a>(
        &'a self,
        request: &'a InstanceRequest,
    ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
        let (failure_mode, error) = if self.has_failure(FailureMode::ProvisionRetained) {
            (
                FailureMode::ProvisionRetained,
                ScriptedVolumeBackendError::ProvisionRetained,
            )
        } else {
            (
                FailureMode::Provision,
                ScriptedVolumeBackendError::Provision,
            )
        };
        self.run_operation(
            OperationSpec {
                context: "create",
                failure_mode,
                error,
            },
            OperationHooks {
                on_attempt: |_: &mut State| {},
                on_success: move |state: &mut State| {
                    state.instance_create_volume_id = request.volume_id.clone();
                    state.events.push(LifecycleEvent::InstanceCreated);
                },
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
        let wait_delay = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .wait_delay;
        Box::pin(async move {
            if let Some(pause) = wait_delay {
                tokio::time::sleep(pause).await;
            }
            self.run_operation(
                OperationSpec {
                    context: "wait_for_ready",
                    failure_mode: FailureMode::Wait,
                    error: ScriptedVolumeBackendError::Wait,
                },
                OperationHooks {
                    on_attempt: |_: &mut State| {},
                    on_success: |_: &mut State| {},
                },
                || InstanceNetworking {
                    public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                    ssh_port: 22,
                },
            )
            .await
        })
    }

    fn cache_may_be_attached(error: &Self::Error) -> bool {
        *error == ScriptedVolumeBackendError::ProvisionRetained
    }

    fn destroy(&self, handle: InstanceHandle) -> BackendFuture<'_, (), Self::Error> {
        self.run_operation(
            OperationSpec {
                context: "destroy",
                failure_mode: FailureMode::Destroy,
                error: ScriptedVolumeBackendError::Destroy,
            },
            OperationHooks {
                on_attempt: move |state: &mut State| {
                    state.destroy_calls += 1;
                    state.destroyed_ids.push(handle.id);
                },
                on_success: |_: &mut State| {},
            },
            || (),
        )
    }
}
