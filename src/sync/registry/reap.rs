//! Leader identity release and reaping helpers for the registry.

use super::{LeaderRelease, RegisteredChild, lock_registry};
use crate::sync::types::LEADER_IDENTITY_LOST_WARNING;

/// Marks the leader's identity as lost and stores a survivor warning.
///
/// A lost leader cannot be signalled safely: its PID or process-group ID may
/// already belong to another process. Returning the warning preserves the
/// first note so a later sweep does not lose it.
pub(super) fn mark_identity_lost(entry: &mut RegisteredChild) -> String {
    entry.release = LeaderRelease::Lost;
    entry.exited = true;
    // A pinned leader can still be signalled through its pidfd, so a wait
    // failure must not mark the registration as already terminated. Without a
    // pin, signalling is refused and the registration is finished here.
    if entry.pin.is_none() {
        entry.terminated = true;
    }
    if entry.stop_note.is_none() {
        entry.stop_note = Some(String::from(LEADER_IDENTITY_LOST_WARNING));
    }
    entry.stop_note.clone().unwrap_or_default()
}

/// Reaps a leader whose exit was observed and returns any stored stop note.
///
/// The runner calls this after its output pipes have drained. Reaping
/// releases the process-group ID, so it happens only once cancellation no
/// longer needs the leader to reserve it.
pub(in crate::sync) fn complete_registered_child(id: u64) -> String {
    let mut registry = lock_registry();
    let Some(entry) = registry.children.iter_mut().find(|entry| entry.id == id) else {
        return String::new();
    };
    reap_exited_child(entry);
    entry.stop_note.clone().unwrap_or_default()
}

/// Reaps an observed leader once its output streams have drained.
fn reap_exited_child(entry: &mut RegisteredChild) {
    if entry.release.is_released() || !entry.exited {
        return;
    }
    if reap_leader(entry) {
        entry.release = LeaderRelease::Reaped;
    }
}

/// Reaps the leader, preferring the pinned pidfd when one is held.
///
/// Reaping through the pidfd leaves the standard `Child`'s awaited-status cache
/// unset, so a pinned group signal still works through the spawn-time pidfd
/// until the registration is dropped.
fn reap_leader(entry: &mut RegisteredChild) -> bool {
    #[cfg(target_os = "linux")]
    if let Some(pin) = entry.pin.as_ref() {
        use rustix::process::{WaitId, WaitIdOptions, waitid};

        return match waitid(WaitId::PidFd(pin.as_fd()), WaitIdOptions::EXITED) {
            Ok(Some(status)) => {
                if entry.exit_status.is_none() {
                    entry.exit_status = Some(super::wait::waitid_exit_status(status));
                }
                true
            }
            Ok(None) => false,
            Err(error) if error == rustix::io::Errno::CHILD => true,
            Err(_) => reap_with_child(entry),
        };
    }
    reap_with_child(entry)
}

/// Reaps the leader through the standard child handle.
fn reap_with_child(entry: &mut RegisteredChild) -> bool {
    if let Ok(status) = entry.child.wait() {
        entry.exit_status = Some(status);
        true
    } else {
        false
    }
}
