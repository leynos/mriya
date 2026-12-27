//! Registration lifecycle helpers for the streaming-child registry.
//!
//! A runner's registration normally disappears when the runner returns. When a
//! stop fails, the leader is still unreaped and must stay registered so a later
//! cancellation sweep can retry; these helpers keep that retention decision
//! with the registry lock in one place.

use super::{Registry, lock_registry};

/// Removes runner registrations whose failed stop was later completed.
///
/// A runner that leaves while its child is unreaped keeps the entry so a later
/// cancellation sweep can retry. Once a retry releases the leader, the entry is
/// no longer needed and is pruned.
pub(super) fn prune_retained_children(registry: &mut Registry) {
    registry
        .children
        .retain(|entry| !(entry.retained_after_runner && entry.release.is_released()));
}

/// Releases a runner's registration, keeping it when the leader is unreaped.
///
/// The runner normally removes its entry when it returns. A failed stop at the
/// deadline leaves the leader running, so removing the entry would discard the
/// only retry path; the entry is retained until a later sweep releases the
/// leader.
pub(super) fn release_registration(id: u64) {
    let mut registry = lock_registry();
    let released = registry
        .children
        .iter()
        .find(|entry| entry.id == id)
        .is_some_and(|entry| entry.release.is_released());
    if released {
        registry.children.retain(|entry| entry.id != id);
        return;
    }
    if let Some(entry) = registry.children.iter_mut().find(|entry| entry.id == id) {
        entry.retained_after_runner = true;
    }
}

/// Removes a registration when its runner leaves, however it leaves.
pub(in crate::sync) struct Registration {
    /// Registration to remove.
    pub(in crate::sync) id: u64,
}

impl Drop for Registration {
    fn drop(&mut self) { release_registration(self.id); }
}

/// Removes the registration `id`, if it is still present.
#[cfg(test)]
pub(in crate::sync) fn deregister_child(id: u64) {
    lock_registry().children.retain(|entry| entry.id != id);
}

/// Reports whether `id` is still registered as retained and unreaped.
#[cfg(test)]
pub(in crate::sync) fn registration_is_retained_unreaped(id: u64) -> bool {
    lock_registry()
        .children
        .iter()
        .any(|entry| entry.id == id && entry.retained_after_runner && !entry.release.is_released())
}

/// Reports whether a registration with `id` is still present.
#[cfg(test)]
pub(in crate::sync) fn registration_exists(id: u64) -> bool {
    lock_registry().children.iter().any(|entry| entry.id == id)
}

/// Drives a failed stop for `id` through the normal termination path.
///
/// Tests use this to leave a registered leader unreaped with a survivor
/// warning, without sending a real signal or blocking on the leader.
#[cfg(test)]
pub(in crate::sync) fn terminate_registered_child_with_failed_stop(id: u64, note: &str) -> String {
    use super::terminate::terminate_with;
    use crate::sync::types::StopOutcome;

    let mut registry = lock_registry();
    registry
        .children
        .iter_mut()
        .find(|entry| entry.id == id)
        .map_or_else(String::new, |entry| {
            terminate_with(entry, |_child, _pgid, _pin| StopOutcome {
                note: note.to_owned(),
                reaped: false,
            })
        })
}
