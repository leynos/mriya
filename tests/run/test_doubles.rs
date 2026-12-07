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

/// Internal mutable state tracked by the scripted backend.
#[derive(Debug, Default)]
struct State {
    fail_on_destroy: bool,
    fail_on_detach: bool,
    wait_delay: Option<Duration>,
    preflight_calls: u32,
    destroy_calls: u32,
    detach_calls: u32,
    events: Vec<&'static str>,
    record_boot_volume: bool,
    cancel_on_ready: Option<mriya::Cancellation>,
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

    pub fn fail_on_destroy(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .fail_on_destroy = true;
    }

    /// Makes `create` record a boot allocation, so a test can prove the report
    /// carries a populated record rather than only its absence.
    pub fn record_boot_volume(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_boot_volume = true;
    }

    /// Cancels `cancellation` when the readiness wait succeeds.
    pub fn cancel_on_ready(&self, cancellation: mriya::Cancellation) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cancel_on_ready = Some(cancellation);
    }

    pub fn preflight_calls(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .preflight_calls
    }

    /// Makes the scripted backend fail a cache detach.
    pub fn fail_on_detach(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .fail_on_detach = true;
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
        _request: &'a InstanceRequest,
    ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
        Box::pin(async move {
            let record = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record_boot_volume;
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
                provisioned: None,
            })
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
                tokio::time::sleep(pause).await;
            }
            let cancellation = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .cancel_on_ready
                .clone();
            if let Some(flag) = cancellation {
                flag.cancel();
            }
            Ok(InstanceNetworking {
                public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                ssh_port: 22,
            })
        })
    }

    fn destroy(&self, _handle: InstanceHandle) -> BackendFuture<'_, (), Self::Error> {
        Box::pin(async move { self.record_teardown(TeardownStep::Destroy) })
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

/// One teardown step the scripted backend can record or fail.
#[derive(Clone, Copy)]
enum TeardownStep {
    /// The instance destroy.
    Destroy,
    /// The cache detach.
    Detach,
}

impl ScriptedBackend {
    /// Records one teardown step and reports whether it should fail.
    fn record_teardown(&self, step: TeardownStep) -> Result<(), ScriptedBackendError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let failed = match step {
            TeardownStep::Destroy => {
                state.destroy_calls += 1;
                state.events.push("destroy");
                state.fail_on_destroy
            }
            TeardownStep::Detach => {
                state.detach_calls += 1;
                state.events.push("detach_volume");
                state.fail_on_detach
            }
        };
        if failed {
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
        Box::pin(async move { self.record_teardown(TeardownStep::Detach) })
    }
}
// weave: run 'weave explain tests/run/test_doubles.rs' for per-hunk detail, 'weave check' to verify
// your resolution
