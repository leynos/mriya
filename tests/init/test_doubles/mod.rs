//! Test doubles for init workflow scenarios.

use std::sync::{Arc, Mutex};

use mriya::{
    InstanceHandle,
    InstanceRequest,
    ProjectKeyStatus,
    VolumeBackend,
    VolumeHandle,
    VolumeRequest,
    backend::BackendFuture,
};
use thiserror::Error;

mod backend;

/// Scripted backend that simulates volume and instance lifecycle operations.
#[derive(Clone, Debug)]
pub struct ScriptedVolumeBackend {
    state: Arc<Mutex<State>>,
}

#[derive(Clone, Copy, Debug)]
enum FailureMode {
    Preflight,
    CreateVolume,
    Provision,
    Wait,
    Detach,
    Destroy,
}

impl FailureMode {
    const fn flag(self) -> u16 {
        match self {
            Self::Preflight => 0b00_0001,
            Self::CreateVolume => 0b00_0010,
            Self::Provision => 0b00_0100,
            Self::Wait => 0b00_1000,
            Self::Detach => 0b01_0000,
            Self::Destroy => 0b10_0000,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Failures(u16);

impl Failures {
    const fn set(&mut self, mode: FailureMode) { self.0 |= mode.flag(); }

    const fn contains(self, mode: FailureMode) -> bool { self.0 & mode.flag() != 0 }
}

#[derive(Debug, Default)]
struct State {
    failures: Failures,
    wait_delay: Option<std::time::Duration>,
    preflight_calls: u32,
    status_calls: u32,
    instance_creates: u32,
    create_volume_calls: u32,
    destroy_calls: u32,
    destroyed_ids: Vec<String>,
    events: Vec<&'static str>,
    status: Option<ProjectKeyStatus>,
    status_project: Option<String>,
    preflight_request: Option<InstanceRequest>,
    created_request: Option<InstanceRequest>,
}

#[derive(Clone)]
struct OperationSpec {
    context: &'static str,
    failure_mode: FailureMode,
    error: ScriptedVolumeBackendError,
}

impl ScriptedVolumeBackend {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
        }
    }

    /// Delays the TCP readiness wait, modelling a slow pre-gate.
    pub fn delay_wait(&self, delay: std::time::Duration) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .wait_delay = Some(delay);
    }

    pub fn fail_preflight(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failures
            .set(FailureMode::Preflight);
    }

    pub fn fail_create_volume(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failures
            .set(FailureMode::CreateVolume);
    }

    pub fn fail_provision(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failures
            .set(FailureMode::Provision);
    }

    pub fn fail_wait(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failures
            .set(FailureMode::Wait);
    }

    pub fn fail_detach(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failures
            .set(FailureMode::Detach);
    }

    pub fn fail_destroy(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failures
            .set(FailureMode::Destroy);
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

    /// Returns the request the last preflight received.
    pub fn preflight_request(&self) -> Option<InstanceRequest> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .preflight_request
            .clone()
    }

    /// Returns the request the last instance create received.
    pub fn created_request(&self) -> Option<InstanceRequest> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .created_request
            .clone()
    }

    pub fn create_volume_calls(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .create_volume_calls
    }

    /// Returns the backend operations in call order.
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

    /// Execute an operation with scripted failure checking.
    fn execute_with_failure_check<T>(
        &self,
        operation: OperationSpec,
        increment: impl FnOnce(&mut State),
        success: impl FnOnce() -> T,
    ) -> Result<T, ScriptedVolumeBackendError> {
        let mut state = self.state.lock().map_err(|err| {
            ScriptedVolumeBackendError::Lock(format!(
                "lock poisoned in {}: {err}",
                operation.context
            ))
        })?;

        state.events.push(operation.context);
        increment(&mut state);

        if state.failures.contains(operation.failure_mode) {
            return Err(operation.error);
        }

        Ok(success())
    }

    fn run_operation<'a, T>(
        &'a self,
        operation: OperationSpec,
        increment: impl FnOnce(&mut State) + Send + 'a,
        success: impl FnOnce() -> T + Send + 'a,
    ) -> BackendFuture<'a, T, ScriptedVolumeBackendError>
    where
        T: Send + 'a,
    {
        Box::pin(async move { self.execute_with_failure_check(operation, increment, success) })
    }
}

/// Errors raised by the scripted backend to model failure points.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum ScriptedVolumeBackendError {
    #[error("preflight failure")]
    Preflight,
    #[error("volume create failure")]
    VolumeCreate,
    #[error("provision failure")]
    Provision,
    #[error("wait failure")]
    Wait,
    #[error("detach failure")]
    Detach,
    #[error("destroy failure")]
    Destroy,
    #[error("{0}")]
    Lock(String),
}

impl VolumeBackend for ScriptedVolumeBackend {
    fn create_volume<'a>(
        &'a self,
        _request: &'a VolumeRequest,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        self.run_operation(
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
        )
    }

    /// Records the detach and reports a scripted failure.
    ///
    /// This is written out rather than routed through `run_operation` so the
    /// double's operations stay visibly distinct: the detach has one boolean
    /// outcome and one counter, and mirroring the other operations' shape
    /// makes four copy-pasted-looking methods.
    fn detach_volume<'a>(
        &'a self,
        _handle: &'a InstanceHandle,
        _volume_id: &'a str,
    ) -> BackendFuture<'a, (), Self::Error> {
        let result = self
            .state
            .lock()
            .map_err(|err| {
                ScriptedVolumeBackendError::Lock(format!("lock poisoned in detach_volume: {err}"))
            })
            .and_then(|mut state| {
                state.events.push("detach_volume");
                if state.failures.contains(FailureMode::Detach) {
                    Err(ScriptedVolumeBackendError::Detach)
                } else {
                    Ok(())
                }
            });

        Box::pin(async move { result })
    }
}
