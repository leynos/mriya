//! Test doubles for the run orchestrator.
//!
//! Provides a scripted backend that records teardown attempts and allows
//! controlled failure of the destroy phase to exercise teardown handling.

use std::{
    net::{IpAddr, Ipv4Addr},
    sync::{Arc, Mutex},
    time::Duration,
};

use mriya::{
    Backend,
    BootVolumeAllocation,
    BootVolumePlan,
    BootVolumeType,
    CompatibilityDefault,
    InstanceHandle,
    InstanceNetworking,
    InstanceRequest,
    ProjectKeyStatus,
    RootVolume,
    VolumeBackend,
    VolumeHandle,
    VolumeRequest,
    backend::BackendFuture,
};
use thiserror::Error;

/// Test double for [`Backend`] that wraps shared [`State`] to record teardown
/// attempts and optionally simulate a destroy failure for orchestrator tests.
#[derive(Clone, Debug)]
pub struct ScriptedBackend {
    state: Arc<Mutex<State>>,
}

/// A scripted failure point the run double can arm.
#[derive(Clone, Copy, Debug)]
enum FailureMode {
    /// Fail the instance destroy.
    Destroy,
    /// Fail the cache detach.
    Detach,
    /// Fail the backend readiness wait.
    Wait,
}

impl FailureMode {
    /// Returns the bit this failure mode owns.
    const fn flag(self) -> u8 {
        match self {
            Self::Destroy => 0b001,
            Self::Detach => 0b010,
            Self::Wait => 0b100,
        }
    }
}

/// The failure points a test has armed.
#[derive(Clone, Copy, Debug, Default)]
struct Failures(u8);

impl Failures {
    /// Arms one failure point.
    const fn set(&mut self, mode: FailureMode) { self.0 |= mode.flag(); }

    /// Returns whether `mode` is armed.
    const fn contains(self, mode: FailureMode) -> bool { self.0 & mode.flag() != 0 }
}

/// Internal mutable state tracked by the scripted backend.
#[derive(Debug, Default)]
struct State {
    failures: Failures,
    wait_delay: Option<Duration>,
    preflight_calls: u32,
    status_calls: u32,
    instance_creates: u32,
    destroy_calls: u32,
    detach_calls: u32,
    destroyed_ids: Vec<String>,
    events: Vec<&'static str>,
    record_boot_volume: bool,
    status: Option<ProjectKeyStatus>,
    status_project: Option<String>,
    created_request: Option<InstanceRequest>,
}

impl ScriptedBackend {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
        }
    }

    /// Delays the TCP readiness wait, modelling a slow pre-gate.
    pub fn delay_wait(&self, delay: Duration) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .wait_delay = Some(delay);
    }

    /// Makes the scripted backend fail its instance destroy.
    pub fn fail_on_destroy(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failures
            .set(FailureMode::Destroy);
    }

    /// Makes `create` record a boot allocation, so a test can prove the report
    /// carries a populated record rather than only its absence.
    pub fn record_boot_volume(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_boot_volume = true;
    }

    pub fn preflight_calls(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .preflight_calls
    }

    /// Scripts the result `project_ssh_key_status` returns.
    ///
    /// The default is [`ProjectKeyStatus::Present`] with one key, so existing
    /// scenarios pass the `project-key` gate unchanged.
    pub fn with_project_key_status(&self, status: ProjectKeyStatus) -> &Self {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .status = Some(status);
        self
    }

    /// Returns the project identifier the last `project_ssh_key_status` call
    /// received, if any.
    pub fn status_project(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .status_project
            .clone()
    }

    /// Returns how many times `project_ssh_key_status` was called.
    pub fn status_calls(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .status_calls
    }

    /// Returns how many instances were created.
    pub fn instance_creates(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .instance_creates
    }

    /// Returns the request the last instance create received.
    pub fn created_request(&self) -> Option<InstanceRequest> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .created_request
            .clone()
    }

    /// Makes the scripted backend fail a cache detach.
    pub fn fail_on_detach(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failures
            .set(FailureMode::Detach);
    }

    /// Makes the scripted backend fail its TCP readiness wait.
    pub fn fail_on_wait(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failures
            .set(FailureMode::Wait);
    }

    /// Returns the identifiers of the handles passed to `destroy`.
    ///
    /// # Returns
    ///
    /// A snapshot of every handle offered to `destroy`, including attempts
    /// whose provider call failed.
    pub fn destroyed_ids(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .destroyed_ids
            .clone()
    }

    /// Returns the teardown events in call order.
    pub fn events(&self) -> Vec<&'static str> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .events
            .clone()
    }

    pub fn destroy_calls(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .destroy_calls
    }
}

/// Error variants surfaced by [`ScriptedBackend`], modelling scripted failure
/// points in backend lifecycle operations.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum ScriptedBackendError {
    /// Raised when the scripted backend is instructed to fail teardown.
    #[error("destroy failure")]
    Destroy,
    /// Raised when the scripted backend is instructed to fail readiness.
    #[error("wait failure")]
    Wait,
    /// Raised if a run test ever asks the backend to create a volume.
    #[error("scripted backend does not create volumes")]
    VolumeUnsupported,
}

impl Backend for ScriptedBackend {
    type Error = ScriptedBackendError;

    /// Reports a fixed local plan, which is enough for the run scenarios: none
    /// of them constrain storage, and the plan's exact values are asserted by
    /// the backend's own tests.
    fn preflight<'a>(
        &'a self,
        _request: &'a InstanceRequest,
    ) -> BackendFuture<'a, BootVolumePlan, Self::Error> {
        Box::pin(async move {
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .preflight_calls += 1;
            Ok(scripted_plan())
        })
    }

    fn create<'a>(
        &'a self,
        request: &'a InstanceRequest,
    ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
        Box::pin(async move {
            let (record, plan) = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.instance_creates += 1;
                state.created_request = Some(request.clone());
                (state.record_boot_volume, scripted_plan())
            };
            Ok(InstanceHandle {
                id: String::from("scripted-id"),
                zone: String::from("test-zone"),
                boot_volume: record.then(|| BootVolumeAllocation {
                    plan,
                    root: RootVolume {
                        id: String::from("vol-root"),
                        volume_type: plan.volume_type,
                        size_bytes: plan.size_bytes,
                    },
                }),
            })
        })
    }

    fn wait_for_ready<'a>(
        &'a self,
        _handle: &'a InstanceHandle,
    ) -> BackendFuture<'a, InstanceNetworking, Self::Error> {
        Box::pin(async move {
            let (delay, should_fail) = {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                (state.wait_delay, state.failures.contains(FailureMode::Wait))
            };
            if let Some(pause) = delay {
                tokio::time::sleep(pause).await;
            }
            if should_fail {
                return Err(ScriptedBackendError::Wait);
            }
            Ok(InstanceNetworking {
                public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                ssh_port: 22,
            })
        })
    }

    fn destroy(&self, handle: InstanceHandle) -> BackendFuture<'_, (), Self::Error> {
        Box::pin(async move { self.record_destroy(handle.id) })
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

/// The plan the run double reports and records.
pub fn scripted_plan() -> BootVolumePlan {
    BootVolumePlan::new(
        BootVolumeType::Local,
        20_000_000_000,
        CompatibilityDefault::default(),
    )
}

impl ScriptedBackend {
    /// Records one destroy, including the handle, and reports the scripted
    /// failure.
    fn record_destroy(&self, id: String) -> Result<(), ScriptedBackendError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.destroy_calls += 1;
        state.events.push("destroy");
        state.destroyed_ids.push(id);
        if state.failures.contains(FailureMode::Destroy) {
            return Err(ScriptedBackendError::Destroy);
        }
        Ok(())
    }

    /// Records one cache detach and reports the scripted failure.
    fn record_detach(&self) -> Result<(), ScriptedBackendError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.detach_calls += 1;
        state.events.push("detach_volume");
        if state.failures.contains(FailureMode::Detach) {
            return Err(ScriptedBackendError::Destroy);
        }
        Ok(())
    }
}

impl VolumeBackend for ScriptedBackend {
    fn create_volume<'a>(
        &'a self,
        _request: &'a VolumeRequest,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        Box::pin(async { Err(ScriptedBackendError::VolumeUnsupported) })
    }

    fn detach_volume<'a>(
        &'a self,
        _handle: &'a InstanceHandle,
        _volume_id: &'a str,
    ) -> BackendFuture<'a, (), Self::Error> {
        Box::pin(async move { self.record_detach() })
    }
}
