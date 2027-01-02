//! Run-control accessors for the diagnostic resource inventory.
//!
//! The inventory is what a forced exit prints so an operator can see which
//! resources may still be billing. Keeping these accessors apart from the
//! stop and deadline state lets the control's cancellation clock stay small
//! and keeps the diagnostic surface easy to audit.

use super::{DiagnosticSnapshot, KnownResource, RunControl, RunInventory};

impl RunControl {
    /// Records the run tag, project, and zone for forced-exit diagnostics.
    ///
    /// # Parameters
    ///
    /// - `run_tag`: production run tag or test correlation tag.
    /// - `project_id`: provider project identifier.
    /// - `zone`: availability zone.
    pub fn set_run_context(
        &self,
        run_tag: impl Into<String>,
        project_id: impl Into<String>,
        zone: impl Into<String>,
    ) {
        self.inventory_mut().set_context(run_tag, project_id, zone);
    }

    /// Records a provider resource identifier as soon as it is known.
    ///
    /// # Parameters
    ///
    /// - `kind`: short resource kind such as `instance` or `volume`.
    /// - `id`: provider identifier.
    pub fn record_resource(&self, kind: impl Into<String>, id: impl Into<String>) {
        self.inventory_mut().record_resource(kind, id);
    }

    /// Returns every resource identifier recorded so far.
    ///
    /// # Returns
    ///
    /// A snapshot of the known resources, in first-seen order.
    #[must_use]
    pub fn known_resources(&self) -> Vec<KnownResource> { self.inventory().known_resources() }

    /// Returns the production run tag, when one was recorded.
    ///
    /// # Returns
    ///
    /// The recorded run tag, if a context was installed.
    #[must_use]
    pub fn run_tag(&self) -> Option<String> { self.inventory().run_tag() }

    /// Captures the facts rendered into the forced-exit diagnostic summary.
    ///
    /// The snapshot names the first stop reason, the run tag, project, zone,
    /// and every known resource identifier, and never contains credentials.
    /// Rendering lives in the presentation layer.
    ///
    /// # Returns
    ///
    /// The diagnostic facts for the current run control state.
    #[must_use]
    pub fn diagnostic_snapshot(&self) -> DiagnosticSnapshot {
        self.inventory().snapshot(self.stop_reason())
    }

    /// Returns a snapshot of the inventory.
    fn inventory(&self) -> std::sync::MutexGuard<'_, RunInventory> {
        self.inner
            .inventory
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Returns a mutable snapshot of the inventory.
    fn inventory_mut(&self) -> std::sync::MutexGuard<'_, RunInventory> { self.inventory() }
}
