//! Test doubles for the run orchestrator: a scripted backend that records
//! teardown attempts and allows controlled destroy failures.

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
    CancelHandle,
    CleanupFailure,
    CleanupReport,
    CompatibilityDefault,
    InstanceHandle,
    InstanceNetworking,
    InstanceRequest,
    ResourceKind,
    ResourceLedger,
    RootVolume,
    Signal,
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

/// One scripted failure point the backend can arm.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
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
    wait_calls: u32,
    wait_entry_at: Option<std::time::Instant>,
    preflight_calls: u32,
    destroy_calls: u32,
    /// Destroys that returned success, as opposed to merely being attempted.
    successful_destroy_calls: u32,
    /// Identifiers of the instances teardown consumed.
    destroyed_ids: Vec<String>,
    events: Vec<&'static str>,
    record_boot_volume: bool,
    /// Cancellation handle fired when the readiness wait succeeds.
    cancel_on_ready: Option<CancelHandle>,
    /// Cancellation handle fired when cleanup starts, modelling a signal
    /// arriving after work failed but during teardown.
    cleanup_signal: Option<CancelHandle>,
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

    /// Makes `create` record a boot allocation, so a test can prove the report
    /// carries a populated record rather than only its absence.
    pub fn record_boot_volume(&self) { self.lock().record_boot_volume = true; }

    /// Interrupts the run through `handle` when the readiness wait succeeds.
    pub fn cancel_on_ready(&self, handle: CancelHandle) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cancel_on_ready = Some(handle);
    }

    pub fn preflight_calls(&self) -> u32 { self.lock().preflight_calls }

    /// Returns when the backend readiness wait was last entered.
    pub fn wait_entry_at(&self) -> Option<std::time::Instant> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .wait_entry_at
    }

    /// Returns how many times the backend readiness wait was entered.
    pub fn wait_calls(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .wait_calls
    }

    /// Makes the scripted backend fail a cache detach.
    pub fn fail_on_detach(&self) { self.lock().failures.set(FailureMode::Detach); }

    /// Makes the backend's TCP readiness wait fail.
    pub fn fail_on_wait(&self) { self.lock().failures.set(FailureMode::Wait); }

    /// Sends `Signal::Interrupt` through `handle` when cleanup starts.
    pub fn signal_during_cleanup(&self, handle: CancelHandle) {
        self.lock().cleanup_signal = Some(handle);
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
    /// Raised when the scripted backend cannot record its allocation.
    #[error("ownership ledger failure: {0}")]
    Ledger(String),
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
        _request: &'a InstanceRequest,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
        Box::pin(async move {
            let record = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record_boot_volume;
            let plan = scripted_plan();
            let handle = InstanceHandle {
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
                provisioned: None,
            };
            ledger
                .record(
                    mriya::ResourceRef::server(&handle.id, &handle.zone),
                    mriya::Disposition::Owned,
                )
                .map_err(|error| ScriptedBackendError::Ledger(error.to_string()))?;
            Ok(handle)
        })
    }

    fn wait_for_ready<'a>(
        &'a self,
        _handle: &'a InstanceHandle,
    ) -> BackendFuture<'a, InstanceNetworking, Self::Error> {
        Box::pin(async move {
            let (delay, should_fail) = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.wait_calls += 1;
                state.wait_entry_at = Some(std::time::Instant::now());
                (state.wait_delay, state.failures.contains(FailureMode::Wait))
            };
            if let Some(pause) = delay {
                tokio::time::sleep(pause).await;
            }
            if should_fail {
                return Err(ScriptedBackendError::Wait);
            }
            let cancellation = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .cancel_on_ready
                .clone();
            if let Some(handle) = cancellation {
                handle.cancel(Signal::Interrupt);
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

    fn cleanup<'a>(
        &'a self,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, CleanupReport, CleanupFailure> {
        let (fail_on_detach, cleanup_signal) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                state.failures.contains(FailureMode::Detach),
                state.cleanup_signal.clone(),
            )
        };
        let entries = ledger.entries();
        // Cleanup is ownership-aware: the ledger is the only record of what
        // was allocated. A double that invents an identifier would pass a run
        // whose create recorded nothing, hiding a broken ledger path.
        let Some(server) = entries.iter().find(|entry| {
            entry.resource.kind() == ResourceKind::Server && entry.resource.id() == "scripted-id"
        }) else {
            let mut failure = CleanupFailure::new();
            failure.add_cause("cleanup found no server in the run's ledger");
            return Box::pin(async { Err(failure) });
        };
        let destroyed_id = server.resource.id().to_owned();
        let destroyed_resource = server.resource.clone();
        let removed = entries
            .iter()
            .filter(|entry| entry.is_deletable())
            .map(|entry| entry.resource.clone())
            .collect();
        let preserved = entries
            .iter()
            .filter(|entry| !entry.is_deletable())
            .map(|entry| entry.resource.clone())
            .collect();
        Box::pin(async move {
            if let Some(handle) = cleanup_signal {
                handle.cancel(Signal::Interrupt);
            }
            if fail_on_detach {
                self.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .events
                    .push("detach_volume");
                let mut failure = CleanupFailure::new();
                failure.add_cause(
                    "cache detach failed; the instance was retained because detachment could not \
                     be confirmed",
                );
                return Err(failure);
            }
            match self.record_destroy(destroyed_id) {
                Ok(()) => Ok(CleanupReport {
                    removed,
                    preserved,
                    warnings: Vec::new(),
                }),
                Err(error) => {
                    let mut failure = CleanupFailure::new();
                    failure.add(destroyed_resource, error.to_string());
                    Err(failure)
                }
            }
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
        state.successful_destroy_calls += 1;
        Ok(())
    }
}

impl VolumeBackend for ScriptedBackend {
    fn device_ref(&self, volume_id: &str) -> mriya::DeviceRef {
        mriya::DeviceRef::new(format!("/dev/disk/by-id/scsi-0SCW_BSSD_{volume_id}"))
    }

    fn create_volume<'a>(
        &'a self,
        _request: &'a VolumeRequest,
        _ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        Box::pin(async { Err(ScriptedBackendError::VolumeUnsupported) })
    }
}
// your resolution
