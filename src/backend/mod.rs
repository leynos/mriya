//! Backend abstraction for provisioning disposable compute instances.

use std::{
    future::Future,
    net::IpAddr,
    pin::Pin,
    time::{Duration, Instant},
};

use thiserror::Error;

use crate::{
    boot_volume::{BootVolumeAllocation, BootVolumePlan},
    cleanup::{CleanupFailure, CleanupReport},
    ownership::ResourceLedger,
    run_control::{RunControl, StopReason},
};

mod request;

pub use request::{InstanceRequest, InstanceRequestBuilder};

/// Handle returned by a backend once an instance has been created.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstanceHandle {
    /// Provider specific identifier for the instance.
    pub id: String,
    /// Zone in which the instance was created.
    pub zone: String,
    /// The boot volume the instance actually reported.
    ///
    /// Absent only for a backend or a test double that records no root
    /// volume; a real Scaleway create always fills it in.
    pub boot_volume: Option<BootVolumeAllocation>,
}

/// Connection details for reaching an instance once it is ready.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstanceNetworking {
    /// Public IPv4 address assigned by the provider.
    pub public_ip: IpAddr,
    /// TCP port for SSH (defaults to 22 on Scaleway).
    pub ssh_port: u16,
}

/// Errors raised by backends.
#[derive(Debug, Error, Eq, PartialEq)]
pub enum BackendError {
    /// Raised when a request is missing a required field.
    #[error("missing or empty field: {0}")]
    Validation(String),
}

/// Outcome of a controlled readiness wait.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReadinessWait {
    /// The instance accepts TCP connections on its SSH port.
    Ready(InstanceNetworking),
    /// The shared run control recorded a stop before readiness completed.
    Stopped(StopReason),
    /// The caller's readiness budget expired, not the run deadline.
    TimedOut,
}

/// Future returned by backend operations.
pub type BackendFuture<'a, T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>;

/// Minimal interface implemented by cloud backends.
pub trait Backend {
    /// Provider specific error type returned by the backend.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Resolves and validates the boot-volume plan without creating anything.
    ///
    /// Callers use this to reject an impossible combination before a billable
    /// resource exists. A preflight is advisory: `create` applies the same
    /// rules again on its own inputs, and a standalone `create` never depends
    /// on a caller having preflighted first. If the catalogue or image list
    /// changes between the two calls, the create's resolution is the one that
    /// governs the server.
    ///
    /// # Parameters
    /// - `request`: the instance request whose boot volume should be resolved.
    ///
    /// # Returns
    /// The plan `create` would send for the same request at the same moment.
    ///
    /// # Errors
    /// Returns the backend's error when the request is impossible or a provider
    /// lookup fails.
    ///
    /// For example, a 20 GB local plan succeeds where the instance type
    /// offers local storage and the image fits, while a size above the type's
    /// maximum fails before any request is made.
    fn preflight<'a>(
        &'a self,
        request: &'a InstanceRequest,
    ) -> BackendFuture<'a, BootVolumePlan, Self::Error>;

    /// Creates a new instance and returns a handle used for subsequent calls.
    ///
    /// Every resource the provider confirms is recorded in `ledger` before the
    /// call returns, including on the error path, so a later
    /// [`Backend::cleanup`] can act on a partially provisioned run.
    ///
    /// # Parameters
    /// - `request`: the instance to create, including its boot storage.
    /// - `ledger`: journal-backed record of every allocation this run owns.
    ///
    /// # Returns
    /// A handle identifying the instance and recording its root volume, when
    /// the backend reported one.
    ///
    /// # Errors
    /// Returns the backend's error when the request is impossible or the
    /// provider rejects the create. Resources recorded before the failure stay
    /// in `ledger`, so the caller must still run [`Backend::cleanup`].
    ///
    /// For example, a valid request yields a handle whose identifier and zone
    /// are then passed to every later call, while an unavailable instance type
    /// returns the backend's error instead of a handle.
    fn create<'a>(
        &'a self,
        request: &'a InstanceRequest,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, InstanceHandle, Self::Error>;

    /// Blocks until the instance accepts TCP connections on its SSH port.
    ///
    /// This is a reachability pre-gate, not proof that SSH works. A fresh
    /// instance can accept a connection before the configured account's key is
    /// installed, so the orchestrators follow this call with an authenticated
    /// probe as the configured user. A backend implementation must not claim
    /// authentication readiness here; it has no identity or user of its own.
    ///
    /// # Parameters
    /// - `handle`: the instance to wait for.
    ///
    /// # Returns
    /// The public address and SSH port to use.
    ///
    /// # Errors
    /// Returns the backend's timeout or provider error when the instance never
    /// becomes reachable.
    ///
    /// For example, an instance that accepts connections yields its public IP
    /// and SSH port, while one that never does returns the backend's timeout
    /// error.
    fn wait_for_ready<'a>(
        &'a self,
        handle: &'a InstanceHandle,
    ) -> BackendFuture<'a, InstanceNetworking, Self::Error>;

    /// Waits for TCP readiness while observing a shared run control.
    ///
    /// A controlled wait must not drop the backend lifecycle future when a
    /// signal arrives: stopping admission means returning a typed stop so the
    /// caller can still reach teardown. The default delegates to
    /// [`Backend::wait_for_ready`], which keeps existing backends usable; a
    /// backend that polls provider state should override it and stop polling
    /// once `control` records a stop or `budget` expires.
    ///
    /// # Parameters
    ///
    /// - `handle`: the instance to wait for.
    /// - `budget`: maximum time the readiness wait may take.
    /// - `control`: shared run control carrying the deadline and stop reason.
    ///
    /// # Returns
    ///
    /// [`ReadinessWait::Ready`] with the reachable networking details,
    /// [`ReadinessWait::Stopped`] when `control` recorded a stop, or
    /// [`ReadinessWait::TimedOut`] when only `budget` expired. The default
    /// implementation ignores `budget` and `control` and reports `Ready` or
    /// the backend error from [`Backend::wait_for_ready`].
    ///
    /// # Errors
    ///
    /// Returns the backend's error when readiness cannot be determined before a
    /// stop or budget expiry.
    fn wait_for_ready_controlled<'a>(
        &'a self,
        handle: &'a InstanceHandle,
        budget: Duration,
        control: &'a RunControl,
    ) -> BackendFuture<'a, ReadinessWait, Self::Error> {
        let _ = budget;
        let ready = self.wait_for_ready(handle);
        let _ = control;
        Box::pin(async move { ready.await.map(ReadinessWait::Ready) })
    }

    /// Destroys the instance and ensures no provider resources remain.
    ///
    /// # Parameters
    /// - `handle`: the instance to destroy.
    ///
    /// # Returns
    /// `Ok(())` once the instance is gone.
    ///
    /// # Errors
    /// Returns the backend's provider error when deletion or its verification
    /// fails, so the caller can report a possible leak.
    ///
    /// For example, a successful teardown resolves once the instance is gone
    /// from the provider's listing, while a provider rejection returns its
    /// error so the caller can report a possible leak.
    ///
    /// This is the narrow teardown used by callers that hold only a handle and
    /// never attached persistent storage — the benchmark harness and create
    /// rollback. A workflow that recorded its allocations must use
    /// [`Backend::cleanup`] instead: deleting a server through the provider
    /// also deletes volumes attached to it.
    fn destroy(&self, handle: InstanceHandle) -> BackendFuture<'_, (), Self::Error>;

    /// Removes every owned resource and verifies the resulting state.
    ///
    /// The postconditions are:
    ///
    /// - every `Owned` server, volume, and public IP named by `ledger` is confirmed absent;
    /// - every `Retained` and `Borrowed` volume is confirmed present and detached from any mriya
    ///   server, with its data untouched;
    /// - borrowed images and keys are never mutated.
    ///
    /// Repeated cleanup is safe: a resource already confirmed absent counts as
    /// success. A provider denial is a failure, reported with the residual
    /// resource identifiers.
    ///
    /// # Parameters
    ///
    /// - `ledger`: every resource the run recorded, with its disposition.
    ///
    /// # Returns
    ///
    /// A [`CleanupReport`] listing what was removed, what was preserved, and
    /// any non-fatal warnings.
    ///
    /// # Errors
    ///
    /// Returns [`CleanupFailure`] with the resource identifiers that may remain
    /// and the causes that prevented verification. A confirmed absence is never
    /// an error; a permission denial always is.
    ///
    /// For example, a ledger holding one server and its root volume resolves
    /// once both are gone, while a ledger whose volume cannot be detached
    /// returns [`CleanupFailure`] naming the server and volume that remain.
    fn cleanup<'a>(
        &'a self,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, CleanupReport, CleanupFailure>;

    /// Removes every owned resource, bounded by `deadline` when one is given.
    ///
    /// Teardown has its own budget, separate from the run deadline. The default
    /// delegates to [`Backend::cleanup`] so existing backends keep their
    /// behaviour; a backend that polls provider state should override it and
    /// stop starting new cleanup work once `deadline` passes.
    ///
    /// # Parameters
    ///
    /// - `ledger`: every resource the run recorded, with its disposition.
    /// - `deadline`: absolute teardown deadline, or `None` for no separate teardown budget.
    ///
    /// # Returns
    ///
    /// A [`CleanupReport`] listing what was removed, what was preserved, and
    /// any non-fatal warnings.
    ///
    /// # Errors
    ///
    /// Returns [`CleanupFailure`] with the resource identifiers that may remain
    /// and the causes that prevented verification. The default implementation
    /// ignores `deadline` and returns the result of [`Backend::cleanup`].
    fn cleanup_until<'a>(
        &'a self,
        ledger: &'a ResourceLedger,
        deadline: Option<Instant>,
    ) -> BackendFuture<'a, CleanupReport, CleanupFailure> {
        let _ = deadline;
        self.cleanup(ledger)
    }
}

#[cfg(test)]
#[path = "defaults_tests.rs"]
mod defaults_tests;
