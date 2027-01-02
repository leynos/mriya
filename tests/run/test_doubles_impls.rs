//! `Backend` trait implementation for the scripted test double.
//!
//! Split from `test_doubles.rs` to keep the double's state and constructor
//! helpers within the module line budget.

use std::{
    net::{IpAddr, Ipv4Addr},
    time::Instant,
};

use mriya::{
    Backend,
    BootVolumeAllocation,
    BootVolumePlan,
    CleanupFailure,
    CleanupReport,
    InstanceHandle,
    InstanceNetworking,
    InstanceRequest,
    ResourceKind,
    ResourceLedger,
    RootVolume,
    Signal,
    backend::BackendFuture,
    run_control::{RunControl, StopReason},
};

use super::{FailureMode, ScriptedBackend, ScriptedBackendError, scripted_plan};

/// Applies the doubles' scripted signal and stop when cleanup starts.
fn apply_cleanup_hooks(
    cleanup_signal: Option<mriya::CancelHandle>,
    cleanup_stop: Option<(RunControl, StopReason)>,
) {
    if let Some(handle) = cleanup_signal {
        handle.cancel(Signal::Interrupt);
    }
    if let Some((control, reason)) = cleanup_stop {
        let _recorded = control.request_stop(reason);
    }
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
            let (record, should_fail) = {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                (
                    state.record_boot_volume,
                    state.failures.contains(FailureMode::Create),
                )
            };
            if should_fail {
                return Err(ScriptedBackendError::Create);
            }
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

    fn wait_for_ready_controlled<'a>(
        &'a self,
        handle: &'a InstanceHandle,
        budget: std::time::Duration,
        control: &'a RunControl,
    ) -> BackendFuture<'a, mriya::backend::ReadinessWait, Self::Error> {
        Box::pin(async move {
            let should_stop = {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.failures.contains(FailureMode::Stopped)
            };
            if should_stop {
                let _recorded = control.request_stop(StopReason::Terminated);
                return Ok(mriya::backend::ReadinessWait::Stopped(
                    StopReason::Terminated,
                ));
            }
            let ready = self.wait_for_ready(handle).await?;
            let _ = budget;
            Ok(mriya::backend::ReadinessWait::Ready(ready))
        })
    }

    fn destroy(&self, handle: InstanceHandle) -> BackendFuture<'_, (), Self::Error> {
        Box::pin(async move { self.record_destroy(handle.id) })
    }

    fn cleanup<'a>(
        &'a self,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, CleanupReport, CleanupFailure> {
        let (fail_on_detach, cleanup_signal, cleanup_stop) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                state.failures.contains(FailureMode::Detach),
                state.cleanup_signal.clone(),
                state.cleanup_stop.clone(),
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
            return Box::pin(async move {
                apply_cleanup_hooks(cleanup_signal, cleanup_stop);
                Err(failure)
            });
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
            apply_cleanup_hooks(cleanup_signal, cleanup_stop);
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

    fn cleanup_until<'a>(
        &'a self,
        ledger: &'a ResourceLedger,
        deadline: Option<Instant>,
    ) -> BackendFuture<'a, CleanupReport, CleanupFailure> {
        self.lock().cleanup_deadlines.push(deadline);
        self.cleanup(ledger)
    }
}
