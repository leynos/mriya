//! Port for the guest-side operations init needs.
//!
//! The init orchestrator depends on this port rather than a concrete SSH
//! syncer. The sync adapter implements it, keeping script construction,
//! report parsing and transport errors out of the domain.

use std::{future::Future, pin::Pin};

use mockable::Env;

use super::format::FormatFailure;
use crate::{
    backend::InstanceNetworking,
    readiness::{AccessReadiness, AccessReadinessFailure},
};

/// Waits for authenticated access and formats the cache volume on the helper.
pub trait GuestFormatter {
    /// Waits until the configured account can authenticate before `readiness`
    /// expires.
    ///
    /// # Parameters
    ///
    /// - `networking`: public address and SSH port of the helper instance.
    /// - `readiness`: remaining bootstrap budget for authentication.
    /// - `env`: environment used to expand a configured `~/` identity.
    ///
    /// # Returns
    ///
    /// `Ok(())` once one authenticated probe succeeds.
    ///
    /// # Errors
    ///
    /// Returns [`AccessReadinessFailure`] when the budget expires or a probe
    /// cannot start.
    fn wait_for_authentication<'a>(
        &'a self,
        networking: &'a InstanceNetworking,
        readiness: AccessReadiness,
        env: &'a dyn Env,
    ) -> Pin<Box<dyn Future<Output = Result<(), AccessReadinessFailure>> + 'a>>;

    /// Formats the new cache volume over an authenticated SSH connection.
    ///
    /// # Parameters
    ///
    /// - `networking`: public address and SSH port of the helper instance.
    /// - `volume_id`: provider identifier whose `volume-<uuid>` serial is resolved on the guest.
    /// - `env`: environment used to expand a configured `~/` identity.
    ///
    /// # Returns
    ///
    /// `Ok(())` only when the adapter parsed the formatter's own success
    /// status.
    ///
    /// # Errors
    ///
    /// Returns [`FormatFailure`] describing a spawn, protocol or refusal
    /// failure.
    fn format_volume(
        &self,
        networking: &InstanceNetworking,
        volume_id: &str,
        env: &dyn Env,
    ) -> Result<(), FormatFailure>;
}
