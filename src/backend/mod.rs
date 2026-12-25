//! Backend abstraction for provisioning disposable compute instances.

use std::net::IpAddr;

pub use contract::{BackendFuture, ProjectKeyStatus};
pub use request::{InstanceRequest, InstanceRequestBuilder};
use thiserror::Error;

use crate::boot_volume::{BootVolumeAllocation, BootVolumePlan};
mod contract;
mod request;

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
    /// # Parameters
    /// - `request`: the instance to create, including its boot storage.
    ///
    /// # Returns
    /// A handle identifying the instance and recording its root volume, when
    /// the backend reported one.
    ///
    /// # Errors
    /// Returns the backend's error when the request is impossible or the
    /// provider rejects the create.
    ///
    /// For example, a valid request yields a handle whose identifier and zone
    /// are then passed to every later call, while an unavailable instance type
    /// returns the backend's error instead of a handle.
    fn create<'a>(
        &'a self,
        request: &'a InstanceRequest,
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
    fn destroy(&self, handle: InstanceHandle) -> BackendFuture<'_, (), Self::Error>;

    /// Reports whether the provider holds an enabled project SSH key.
    ///
    /// This is a read-only, advisory query, like [`Backend::preflight`]. The
    /// orchestrators call it before any billable operation in `project-key`
    /// mode, always for the project the request targets. A backend that cannot
    /// answer the query, including one that does not support the listing,
    /// returns `Ok(ProjectKeyStatus::Unknown { reason })`; the default
    /// implementation does so with the reason `"not supported by this
    /// backend"`, so a backend that has no key listing keeps compiling and the
    /// gate treats the state as unconfirmed rather than empty.
    ///
    /// `Present` proves only that the provider holds at least one enabled key.
    /// It does not prove that the key reaches the instance or that the local
    /// SSH client holds the matching private key.
    ///
    /// # Parameters
    /// - `project_id`: the provider project the request targets. It is the same identifier `create`
    ///   sends, so the gate checks the project that would be billed rather than a configured
    ///   default that may differ.
    ///
    /// # Returns
    /// `Present { count }` when at least one enabled key exists, `Empty` only
    /// when the provider confirmed there are none, and `Unknown { reason }` for
    /// every failure or inconsistency, including a backend that does not
    /// support the query.
    ///
    /// # Errors
    /// Returns the backend's error only when the failure prevents the query
    /// from producing a status at all, such as a misconfiguration discovered at
    /// call time. A provider refusal, transport failure or decoding failure is
    /// reported as `Ok(ProjectKeyStatus::Unknown { reason })`, because the
    /// gate's contract is a three-state answer and never treats an
    /// unconfirmable listing as empty.
    ///
    /// For example, a Scaleway backend with `SSHKeysReadOnly` returns
    /// `Present { count: 1 }` for a project with one enabled key and `Empty`
    /// for a project with none, while a restricted API key returns `Unknown`.
    fn project_ssh_key_status<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BackendFuture<'a, ProjectKeyStatus, Self::Error> {
        let _ = project_id;
        Box::pin(async {
            Ok(ProjectKeyStatus::Unknown {
                reason: String::from("not supported by this backend"),
            })
        })
    }
}
