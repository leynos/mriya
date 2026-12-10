//! Test doubles for the run orchestrator.
//!
//! Provides a scripted backend that records teardown attempts and allows
//! controlled failure of the destroy and detach phases to exercise teardown
//! handling. The volume operations are inert: the run orchestrator uses them
//! to detach a configured cache, and the double records the volume ID it was
//! asked to detach so ordering assertions can prove the cache is not deleted
//! with the server.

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
    RootVolume,
    TeardownFailure,
    TeardownStage,
    VolumeBackend,
    VolumeHandle,
    VolumeRequest,
    VolumeState,
    VolumeStatus,
    backend::BackendFuture,
};
use thiserror::Error;

/// Test double for [`Backend`] and [`VolumeBackend`] that wraps shared
/// [`State`] to record teardown attempts and optionally simulate a failure.
#[derive(Clone, Debug)]
pub struct ScriptedBackend {
    state: Arc<Mutex<State>>,
    event_log: Option<Arc<Mutex<Vec<String>>>>,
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
    destroy_calls: u32,
    destroyed_ids: Vec<String>,
    teardown_volume_id: Option<String>,
    record_boot_volume: bool,
    events: Vec<&'static str>,
}

impl ScriptedBackend {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
            event_log: None,
        }
    }

    /// Creates a backend that appends lifecycle events to a shared log.
    pub fn with_event_log(event_log: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            event_log: Some(event_log),
            ..Self::new()
        }
    }

    /// Records one lifecycle event when a shared log is attached.
    fn record(&self, event: &str) {
        if let Some(log) = &self.event_log
            && let Ok(mut events) = log.lock()
        {
            events.push(event.to_owned());
        }
    }

    /// Locks the shared state, recovering from a poisoned mutex.
    fn lock_state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Makes the scripted backend fail its instance destroy.
    pub fn fail_on_destroy(&self) { self.lock_state().failures.set(FailureMode::Destroy); }

    /// Makes the scripted backend fail a cache detach.
    pub fn fail_on_detach(&self) { self.lock_state().failures.set(FailureMode::Detach); }

    /// Makes the scripted backend fail its TCP readiness wait.
    pub fn fail_on_wait(&self) { self.lock_state().failures.set(FailureMode::Wait); }

    /// Delays the backend's TCP readiness by `delay`.
    pub fn delay_wait(&self, delay: Duration) { self.lock_state().wait_delay = Some(delay); }

    /// Returns the ordered teardown events the double recorded.
    pub fn events(&self) -> Vec<&'static str> { self.lock_state().events.clone() }

    /// Returns the identifiers of the handles passed to `destroy`.
    ///
    /// # Returns
    ///
    /// A snapshot of every handle offered to `destroy`, including attempts
    /// whose provider call failed.
    pub fn destroyed_ids(&self) -> Vec<String> { self.lock_state().destroyed_ids.clone() }

    /// Makes `create` record a boot allocation, so a test can prove the report
    /// carries a populated record rather than only its absence.
    pub fn record_boot_volume(&self) { self.lock_state().record_boot_volume = true; }

    pub fn preflight_calls(&self) -> u32 { self.lock_state().preflight_calls }

    pub fn destroy_calls(&self) -> u32 { self.lock_state().destroy_calls }

    /// Returns the cache identifier supplied to the last teardown.
    pub fn teardown_volume_id(&self) -> Option<String> {
        self.lock_state().teardown_volume_id.clone()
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
}

/// Wraps an already-computed value in a ready backend future.
fn immediate<'a, T: Send + 'a>(value: T) -> BackendFuture<'a, T, ScriptedBackendError> {
    Box::pin(async move { Ok(value) })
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
            self.lock_state().preflight_calls += 1;
            Ok(scripted_plan())
        })
    }

    fn create<'a>(
        &'a self,
        _request: &'a InstanceRequest,
    ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
        Box::pin(async move {
            let record = self.lock_state().record_boot_volume;
            let plan = scripted_plan();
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
                let state = self.lock_state();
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
}

impl ScriptedBackend {
    /// Records one destroy, including the handle, and reports the scripted
    /// failure.
    fn record_destroy(&self, id: String) -> Result<(), ScriptedBackendError> {
        let mut state = self.lock_state();
        state.destroy_calls += 1;
        state.events.push("destroy");
        state.destroyed_ids.push(id);
        if state.failures.contains(FailureMode::Destroy) {
            return Err(ScriptedBackendError::Destroy);
        }
        Ok(())
    }

    /// Records one ordered teardown and reports its scripted failure.
    ///
    /// A supplied cache is detached before the server is destroyed, and a
    /// detach failure ends the teardown before any destroy attempt.
    fn record_teardown(
        &self,
        handle_id: &str,
        volume_id: Option<&str>,
    ) -> Result<(), TeardownFailure<ScriptedBackendError>> {
        self.record("teardown");
        let mut state = self.lock_state();
        state.teardown_volume_id = volume_id.map(str::to_owned);
        if volume_id.is_some() {
            state.events.push("detach_volume");
        }
        if volume_id.is_some() && state.failures.contains(FailureMode::Detach) {
            return Err(TeardownFailure {
                stage: TeardownStage::Detaching,
                source: ScriptedBackendError::Destroy,
            });
        }
        state.events.push("destroy");
        state.destroy_calls += 1;
        state.destroyed_ids.push(handle_id.to_owned());
        if state.failures.contains(FailureMode::Destroy) {
            return Err(TeardownFailure {
                stage: TeardownStage::Destroying,
                source: ScriptedBackendError::Destroy,
            });
        }
        Ok(())
    }
}

impl VolumeBackend for ScriptedBackend {
    fn create_volume<'a>(
        &'a self,
        _request: &'a VolumeRequest,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        immediate(VolumeHandle {
            id: String::from("vol-123"),
            zone: String::from("test-zone"),
        })
    }

    fn get_volume<'a>(
        &'a self,
        _zone: &'a str,
        _volume_id: &'a str,
    ) -> BackendFuture<'a, VolumeState, Self::Error> {
        immediate(volume_state())
    }

    fn wait_for_volume_status<'a>(
        &'a self,
        _zone: &'a str,
        _volume_id: &'a str,
        _status: VolumeStatus,
    ) -> BackendFuture<'a, VolumeState, Self::Error> {
        immediate(volume_state())
    }

    fn delete_volume<'a>(
        &'a self,
        _handle: &'a VolumeHandle,
    ) -> BackendFuture<'a, (), Self::Error> {
        immediate(())
    }

    fn attach_volume<'a>(
        &'a self,
        _handle: &'a InstanceHandle,
        _volume_id: &'a str,
    ) -> BackendFuture<'a, (), Self::Error> {
        immediate(())
    }

    fn detach_volume<'a>(
        &'a self,
        _handle: &'a InstanceHandle,
        _volume_id: &'a str,
    ) -> BackendFuture<'a, (), Self::Error> {
        Box::pin(async move {
            let mut state = self.lock_state();
            state.events.push("detach_volume");
            if state.failures.contains(FailureMode::Detach) {
                return Err(ScriptedBackendError::Destroy);
            }
            Ok(())
        })
    }

    fn teardown<'a>(
        &'a self,
        handle: &'a InstanceHandle,
        volume_id: Option<&'a str>,
    ) -> BackendFuture<'a, (), TeardownFailure<Self::Error>> {
        Box::pin(async move { self.record_teardown(&handle.id, volume_id) })
    }
}

/// Builds the available volume state the double reports.
fn volume_state() -> VolumeState {
    VolumeState {
        id: String::from("vol-123"),
        zone: String::from("test-zone"),
        project_id: String::from("project"),
        status: VolumeStatus::Available,
        volume_type: String::from("sbs_5k"),
        storage_class: Some(String::from("sbs")),
        size_bytes: 10_000_000_000,
        references: Some(Vec::new()),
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
