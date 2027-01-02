//! Backend abstraction for provisioning disposable compute instances.
//!
//! This module defines the `Backend` port, its request and handle values, and
//! the backend error type used by every provider implementation. The run,
//! benchmark and janitor layers depend on this port rather than on Scaleway
//! types, so a provider can be swapped without changing run policy.

use std::{future::Future, net::IpAddr, pin::Pin};

use thiserror::Error;

use crate::{
    boot_volume::{BootVolumeAllocation, BootVolumePlan, BootVolumeType},
    cleanup::{CleanupFailure, CleanupReport},
    ownership::ResourceLedger,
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
    /// Requested and provider-reported identity details the backend could
    /// observe at create time.
    ///
    /// Absent for a backend or test double that does not record them. The
    /// manifest records the gap as unknown rather than guessing a value.
    pub provisioned: Option<ProvisionedDetails>,
}

/// Requested and provider-reported identity captured when an instance is
/// created.
///
/// The submitted image identifier is what this client resolved and sent; the
/// provider-reported fields are what the create response echoed back. Keeping
/// both lets a reader distinguish "we asked for this" from "the provider says
/// it supplied this".
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProvisionedDetails {
    /// Image identifier this client resolved and submitted.
    pub submitted_image_id: Option<String>,
    /// Image identifier the provider reported.
    pub provider_image_id: Option<String>,
    /// Image name the provider reported.
    pub provider_image_name: Option<String>,
    /// Commercial type the provider reported.
    pub reported_commercial_type: Option<String>,
}

impl ProvisionedDetails {
    /// Creates details carrying only the submitted image identifier.
    ///
    /// For example, a backend that cannot read provider fields still records
    /// the image it asked for.
    #[must_use]
    pub const fn from_submitted_image(submitted_image_id: String) -> Self {
        Self {
            submitted_image_id: Some(submitted_image_id),
            provider_image_id: None,
            provider_image_name: None,
            reported_commercial_type: None,
        }
    }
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
    /// Raised when a supplied field carries a value the backend rejects.
    #[error("invalid value: {0}")]
    InvalidValue(String),
}

/// Future returned by backend operations.
pub type BackendFuture<'a, T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>;

/// Minimal interface implemented by cloud backends.
pub trait Backend {
    /// Provider specific error type returned by the backend.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Returns the provider's identifier for a boot-volume kind.
    ///
    /// Provenance manifests record the storage kind in the provider's own
    /// vocabulary, so the adapter supplies the name rather than the run layer
    /// importing a specific backend. The default is the provider-neutral
    /// label; an adapter whose API uses different identifiers overrides it.
    ///
    /// For example, the Scaleway adapter answers `l_ssd` where the default
    /// would answer `local`.
    fn volume_type_name(&self, volume_type: BootVolumeType) -> String {
        volume_type.label().to_owned()
    }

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
}
