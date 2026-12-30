//! Active local child tracking for repeated-signal termination.
//!
//! The run records the registry id of its active local child so a repeated
//! signal can terminate that child and its process group through the
//! spawn-time pin. This module owns the registration, clearing and bounded
//! termination attempt so the stop and deadline state in `RunControl` stays
//! independent of OS process management.

use std::sync::atomic::Ordering;

use super::RunControl;

impl RunControl {
    /// Registers a pinned child registration as the active local command.
    ///
    /// The registry entry identified by `id` owns the spawn-time leader pin,
    /// so a repeated signal terminates the child and its process group via
    /// that pin and never falls back to a numeric process-group ID.
    ///
    /// # Parameters
    ///
    /// - `id`: registration identifier returned when the child was registered.
    pub fn register_active_group(&self, id: u64) {
        self.inner.active_child.id.store(id, Ordering::Release);
    }

    /// Reports whether an active local child registration is published.
    ///
    /// # Returns
    ///
    /// `true` when a registered child is currently the active local group.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn has_active_group(&self) -> bool {
        self.inner.active_child.id.load(Ordering::Acquire) != 0
    }

    /// Clears the active registration when it is still `id`.
    ///
    /// Call this in the same step that reaps the registered leader and
    /// releases the registration, so a stale id is never signalled after the
    /// registration is gone.
    ///
    /// # Parameters
    ///
    /// - `id`: registration identifier that has been reaped and released.
    pub fn clear_active_group(&self, id: u64) {
        let _swapped =
            self.inner
                .active_child
                .id
                .compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire);
    }

    /// Makes one bounded attempt to stop the active local child through its
    /// spawn-time pin.
    ///
    /// # Returns
    ///
    /// `true` when an active registration was present and terminated through
    /// the pin, `false` when no child is registered or the registry refused
    /// because the child carried no pin.
    #[must_use]
    pub fn stop_active_group(&self) -> bool {
        let id = self.inner.active_child.id.load(Ordering::Acquire);
        id != 0 && crate::sync::registry::terminate_pinned_child(id)
    }
}
