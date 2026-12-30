//! Test doubles for the run orchestrator.
//!
//! Provides a scripted backend that records teardown attempts and allows
//! controlled failure of the destroy phase to exercise teardown handling.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use mriya::{
    BootVolumePlan,
    BootVolumeType,
    CancelHandle,
    CompatibilityDefault,
    run_control::{RunControl, StopReason},
};

/// Test double for [`Backend`] recording teardown attempts and scripted failures.
#[derive(Clone, Debug)]
pub struct ScriptedBackend {
    pub(super) state: Arc<Mutex<State>>,
}

/// One scripted failure point the backend can arm.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FailureMode {
    /// Fail the instance destroy.
    Destroy,
    /// Fail the cache detach.
    Detach,
    /// Fail the backend readiness wait.
    Wait,
    /// Fail the instance create.
    Create,
    /// Report readiness stopped by the shared control.
    Stopped,
}

impl FailureMode {
    /// Returns the bit this failure mode owns.
    const fn flag(self) -> u8 {
        match self {
            Self::Destroy => 0b001,
            Self::Detach => 0b010,
            Self::Wait => 0b100,
            Self::Stopped => 0b1000,
            Self::Create => 0b10000,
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
pub(super) struct State {
    failures: Failures,
    wait_delay: Option<Duration>,
    preflight_calls: u32,
    destroy_calls: u32,
    /// Destroys that returned success, as opposed to merely being attempted.
    successful_destroy_calls: u32,
    /// Identifiers of the instances teardown consumed.
    destroyed_ids: Vec<String>,
    events: Vec<&'static str>,
    record_boot_volume: bool,
    /// Cancellation handle fired when cleanup starts, modelling a signal
    /// arriving after work failed but during teardown.
    cleanup_signal: Option<CancelHandle>,
    /// Shared run control stopped when cleanup starts.
    cleanup_stop: Option<(RunControl, StopReason)>,
    /// Teardown deadlines supplied to `cleanup_until`, in call order.
    cleanup_deadlines: Vec<Option<Instant>>,
}

impl ScriptedBackend {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
        }
    }

    /// Locks the tracked state, recovering poison as the production ledger
    /// does so a failed test cannot hide its own recorded evidence.
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Delays the TCP readiness wait, modelling a slow pre-gate.
    pub fn delay_wait(&self, delay: Duration) { self.lock().wait_delay = Some(delay); }

    pub fn fail_on_destroy(&self) { self.lock().failures.set(FailureMode::Destroy); }

    /// Makes `create` record a boot allocation for report assertions.
    pub fn record_boot_volume(&self) { self.lock().record_boot_volume = true; }

    pub fn preflight_calls(&self) -> u32 { self.lock().preflight_calls }

    /// Makes the scripted backend fail a cache detach.
    pub fn fail_on_detach(&self) { self.lock().failures.set(FailureMode::Detach); }

    /// Makes the backend's TCP readiness wait fail.
    pub fn fail_on_wait(&self) { self.lock().failures.set(FailureMode::Wait); }

    /// Makes the backend's instance create fail.
    pub fn fail_on_create(&self) { self.lock().failures.set(FailureMode::Create); }

    /// Makes the controlled readiness wait report a recorded stop.
    pub fn stop_on_wait(&self) { self.lock().failures.set(FailureMode::Stopped); }

    /// Sends `Signal::Interrupt` through `handle` when cleanup starts.
    pub fn signal_during_cleanup(&self, handle: CancelHandle) {
        self.lock().cleanup_signal = Some(handle);
    }

    /// Records `reason` on `control` when cleanup starts.
    ///
    /// # Parameters
    ///
    /// - `control`: shared run control stopped when cleanup starts.
    /// - `reason`: stop reason recorded at cleanup start.
    pub fn stop_during_cleanup(&self, control: RunControl, reason: StopReason) {
        self.lock().cleanup_stop = Some((control, reason));
    }

    /// Returns the teardown deadlines supplied to `cleanup_until`.
    ///
    /// # Returns
    ///
    /// A snapshot of the deadlines in call order, `None` when unset.
    pub fn cleanup_deadlines(&self) -> Vec<Option<Instant>> {
        self.lock().cleanup_deadlines.clone()
    }

    /// Returns the identifiers of the handles passed to `destroy`.
    ///
    /// # Returns
    ///
    /// A snapshot of every handle the teardown path consumed, including
    /// attempts whose provider call failed.
    pub fn destroyed_ids(&self) -> Vec<String> { self.lock().destroyed_ids.clone() }

    /// Returns the teardown events in call order.
    pub fn events(&self) -> Vec<&'static str> { self.lock().events.clone() }

    pub fn destroy_calls(&self) -> u32 { self.lock().destroy_calls }

    /// Returns how many destroys returned success.
    ///
    /// The attempt counter increments before a scripted failure, so only this
    /// value distinguishes a completed teardown from one that failed.
    pub fn successful_destroy_calls(&self) -> u32 { self.lock().successful_destroy_calls }
}

pub use test_doubles_error::ScriptedBackendError;

#[path = "test_doubles_error.rs"]
mod test_doubles_error;

#[path = "test_doubles_volume.rs"]
mod test_doubles_volume;

#[path = "test_doubles_impls.rs"]
mod test_doubles_impls;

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
        state.successful_destroy_calls += 1;
        Ok(())
    }
}
