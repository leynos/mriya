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
    destroyed_ids: Vec<String>,
    /// Cache ID the formatter instance was created with.
    instance_create_volume_id: Option<String>,
    /// Pending ID recorded by a readiness poll before its success is known.
    pending_waited_volume_id: Option<String>,
    /// Cache ID that reported `available`.
    available_volume_id: Option<String>,
    /// Volume IDs whose creation completed.
    created_volume_ids: Vec<String>,
    /// Pending ID recorded by a delete call before its success is known.
    pending_deleted_volume_id: Option<String>,
    /// Volume IDs whose deletion completed.
    deleted_volume_ids: Vec<String>,
    /// Delay applied before the backend reports TCP readiness.
    wait_delay: Option<std::time::Duration>,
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
    /// Delays the backend's TCP readiness by `delay`.
    pub fn delay_wait(&self, delay: std::time::Duration) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .wait_delay = Some(delay);
    }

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

    /// Returns the cache ID the formatter instance was created with.
    ///
    /// # Returns
    ///
    /// `Some` with the request's volume ID when an instance was created, or
    /// `None` when creation failed or the request carried no cache.
    pub fn instance_create_volume_id(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .instance_create_volume_id
            .clone()
    }

    /// Returns the cache ID that reported `available` to the readiness poll.
    pub fn available_volume_id(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .available_volume_id
            .clone()
    }

    /// Returns the volume IDs whose creation completed.
    pub fn created_volume_ids(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .created_volume_ids
            .clone()
    }

    /// Returns the volume IDs whose deletion completed.
    pub fn deleted_volume_ids(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .deleted_volume_ids
            .clone()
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
        handle_id: &str,
        volume_id: Option<&str>,
    ) -> Result<(), TeardownFailure<ScriptedVolumeBackendError>> {
        let mut state = self.state.lock().map_err(|err| TeardownFailure {
            stage: TeardownStage::Stopping,
            source: ScriptedVolumeBackendError::Lock(format!("lock poisoned in teardown: {err}")),
        })?;
        state.teardown_calls += 1;
        state.teardown_volume_id = volume_id.map(str::to_owned);

        // Only a supplied cache is detached. A no-cache teardown proceeds
        // straight to the destroy attempt, even when a detach failure is armed.
        if volume_id.is_some() {
            // A detach failure means the destroy is never attempted, so the
            // counter must stay put; a failed destroy attempt still counts.
            if state.failures.contains(FailureMode::Detach) {
                return Err(TeardownFailure {
                    stage: TeardownStage::Detaching,
                    source: ScriptedVolumeBackendError::Detach,
                });
            }
            state.events.push(LifecycleEvent::DetachVolume);
        }
        state.events.push(LifecycleEvent::Teardown);
        state.destroy_calls += 1;
        state.destroyed_ids.push(handle_id.to_owned());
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

/// A no-cache teardown must not consume an armed detach failure.
#[test]
fn a_no_cache_teardown_skips_the_armed_detach_failure() {
    let backend = ScriptedVolumeBackend::new();
    backend.fail_detach();
    backend
        .run_teardown("instance-123", None)
        .expect("a no-cache teardown does not detach");
    assert_eq!(
        backend.destroy_calls(),
        1,
        "the destroy attempt must still run"
    );
    assert!(
        !backend.events().contains(&LifecycleEvent::DetachVolume),
        "no detach event may be recorded without a volume"
    );
}

mod backend;
mod volume;
