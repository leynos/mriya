//! Test doubles for init workflow scenarios.

use std::sync::{Arc, Mutex};

use mriya::{TeardownFailure, TeardownStage, backend::BackendFuture};
use thiserror::Error;

use super::doubles_support::{FailureMode, Failures, LifecycleEvent};

/// Scripted backend that simulates volume and instance lifecycle operations.
#[derive(Clone, Debug)]
pub struct ScriptedVolumeBackend {
    state: Arc<Mutex<State>>,
}

#[derive(Debug, Default)]
struct State {
    failures: Failures,
    legacy_volume: bool,
    preflight_calls: u32,
    create_volume_calls: u32,
    delete_volume_calls: u32,
    teardown_calls: u32,
    teardown_volume_id: Option<String>,
    destroy_calls: u32,
    events: Vec<LifecycleEvent>,
}

#[derive(Clone)]
struct OperationSpec {
    context: &'static str,
    failure_mode: FailureMode,
    error: ScriptedVolumeBackendError,
}

/// Callbacks that record one scripted operation.
///
/// `on_attempt` runs before the scripted failure check, so counters observe a
/// failed call; `on_success` runs only after the check, so a completed-event
/// log never records a failure as a success.
struct OperationHooks<A, S> {
    on_attempt: A,
    on_success: S,
}

/// Hooks for the volume double, whose callbacks capture nothing.
type VolumeHooks = OperationHooks<fn(&mut State), fn(&mut State)>;

impl ScriptedVolumeBackend {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
        }
    }

    /// Marks one scripted failure mode as active.
    fn set_failure(&self, mode: FailureMode) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failures
            .set(mode);
    }

    /// Reports the configured volume as a legacy `b_ssd` volume.
    pub fn with_legacy_volume(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .legacy_volume = true;
    }

    /// Reports whether the double currently models a legacy volume.
    pub(super) fn is_legacy(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .legacy_volume
    }

    /// Makes the boot-plan preflight fail before any volume is created.
    pub fn fail_preflight(&self) { self.set_failure(FailureMode::Preflight); }

    pub fn fail_create_volume(&self) { self.set_failure(FailureMode::CreateVolume); }

    pub fn fail_volume_ready(&self) { self.set_failure(FailureMode::VolumeReady); }

    /// Fails the legacy lookup while the readiness wait still succeeds.
    pub fn fail_volume_lookup(&self) { self.set_failure(FailureMode::VolumeLookup); }

    pub fn fail_delete_volume(&self) { self.set_failure(FailureMode::DeleteVolume); }

    pub fn fail_provision(&self) { self.set_failure(FailureMode::Provision); }

    /// Fails provisioning in a way that may have retained the cache attached.
    pub fn fail_provision_retained(&self) { self.set_failure(FailureMode::ProvisionRetained); }

    /// Reports whether a failure mode is active.
    pub fn has_failure(&self, mode: FailureMode) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failures
            .contains(mode)
    }

    pub fn fail_wait(&self) { self.set_failure(FailureMode::Wait); }

    pub fn fail_detach(&self) { self.set_failure(FailureMode::Detach); }

    pub fn fail_destroy(&self) { self.set_failure(FailureMode::Destroy); }

    pub fn preflight_calls(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .preflight_calls
    }

    pub fn create_volume_calls(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .create_volume_calls
    }

    pub fn destroy_calls(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .destroy_calls
    }

    pub fn delete_volume_calls(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .delete_volume_calls
    }

    /// Returns the lifecycle events observed so far, in order.
    pub fn events(&self) -> Vec<LifecycleEvent> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .events
            .clone()
    }

    pub fn teardown_calls(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .teardown_calls
    }

    /// Returns the cache identifier supplied to the last teardown.
    pub fn teardown_volume_id(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .teardown_volume_id
            .clone()
    }

    /// Records one ordered-teardown attempt and reports its scripted failure.
    fn run_teardown(
        &self,
        volume_id: Option<&str>,
    ) -> Result<(), TeardownFailure<ScriptedVolumeBackendError>> {
        let mut state = self.state.lock().map_err(|err| TeardownFailure {
            stage: TeardownStage::Stopping,
            source: ScriptedVolumeBackendError::Lock(format!("lock poisoned in teardown: {err}")),
        })?;
        state.teardown_calls += 1;
        state.teardown_volume_id = volume_id.map(str::to_owned);
        state.events.push(LifecycleEvent::Teardown);

        // A detach failure means the destroy is never attempted, so the
        // counter must stay put; a failed destroy attempt still counts.
        if state.failures.contains(FailureMode::Detach) {
            return Err(TeardownFailure {
                stage: TeardownStage::Detaching,
                source: ScriptedVolumeBackendError::Detach,
            });
        }
        state.destroy_calls += 1;
        if state.failures.contains(FailureMode::Destroy) {
            return Err(TeardownFailure {
                stage: TeardownStage::Destroying,
                source: ScriptedVolumeBackendError::Destroy,
            });
        }
        state.events.push(LifecycleEvent::TeardownCompleted);
        Ok(())
    }

    /// Execute an operation, recording the attempt and the completed event
    /// separately.
    ///
    /// The attempt counter runs before the scripted failure check so a failed
    /// call is still observed; the completed event runs only after the check
    /// passes, so a failure never records a success transition.
    fn execute_with_failure_check<T>(
        &self,
        operation: OperationSpec,
        hooks: OperationHooks<impl FnOnce(&mut State), impl FnOnce(&mut State)>,
        success: impl FnOnce() -> T,
    ) -> Result<T, ScriptedVolumeBackendError> {
        let mut state = self.state.lock().map_err(|err| {
            ScriptedVolumeBackendError::Lock(format!(
                "lock poisoned in {}: {err}",
                operation.context
            ))
        })?;

        (hooks.on_attempt)(&mut state);

        if state.failures.contains(operation.failure_mode) {
            return Err(operation.error);
        }

        (hooks.on_success)(&mut state);
        Ok(success())
    }

    fn run_operation<'a, T>(
        &'a self,
        operation: OperationSpec,
        hooks: OperationHooks<
            impl FnOnce(&mut State) + Send + 'a,
            impl FnOnce(&mut State) + Send + 'a,
        >,
        success: impl FnOnce() -> T + Send + 'a,
    ) -> BackendFuture<'a, T, ScriptedVolumeBackendError>
    where
        T: Send + 'a,
    {
        Box::pin(async move { self.execute_with_failure_check(operation, hooks, success) })
    }
}

/// Errors raised by the scripted backend to model failure points.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum ScriptedVolumeBackendError {
    #[error("preflight failure")]
    Preflight,
    #[error("volume create failure")]
    VolumeCreate,
    #[error("volume readiness failure")]
    VolumeReady,
    #[error("volume delete failure")]
    DeleteVolume,
    #[error("provision failure")]
    Provision,
    #[error("provision failure with a possibly attached cache")]
    ProvisionRetained,
    #[error("wait failure")]
    Wait,
    #[error("detach failure")]
    Detach,
    #[error("destroy failure")]
    Destroy,
    #[error("{0}")]
    Lock(String),
}

mod backend;
mod volume;
