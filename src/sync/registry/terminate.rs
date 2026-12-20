//! Identity-checked termination of registered children.
//!
//! A leader's PID and process-group ID may already be reused once the leader
//! has been reaped by another path. Termination therefore verifies the leader's
//! identity immediately before signalling and refuses both group and direct
//! child signals when that identity cannot be established. The registry keeps
//! the survivor warning so the runner can report it.

use std::process::Child;

#[cfg(unix)]
use super::super::types::GROUP_UNREAPED_WARNING;
use super::{
    super::types::process_kill_tree,
    LeaderRelease,
    RegisteredChild,
    identity::{LeaderCheck, check_leader_identity},
    mark_identity_lost,
};

/// Stops `entry`'s child, and its whole process group when it leads one.
///
/// The group signal goes through `mriya_process_group`, whose guard admits
/// only an ordinary group ID; a refused or absent group still stops the direct
/// child.
///
/// The leader may already have exited and remain an unreaped zombie: that
/// keeps its process-group ID reserved while the signal is delivered, so the
/// group cannot have been reused by an unrelated process. If the child has
/// already been reaped or its identity can no longer be verified, signalling
/// is refused and the note reports that a descendant may remain alive.
///
/// Returns the group signal's cleanup note, which is empty when the group was
/// signalled successfully or nothing remained to signal. The caller folds a
/// non-empty note into the error it reports, so a group that could not be
/// stopped is not mistaken for a clean stop. A note stored by an earlier
/// termination is returned unchanged, so it is not lost on a second sweep.
pub(super) fn terminate(entry: &mut RegisteredChild) -> String {
    terminate_with(entry, process_kill_tree)
}

/// [`terminate`] with the child-stopping operation supplied by the caller.
///
/// Tests inject a recording stopper so they can prove the group is never
/// signalled after the leader has been reaped without reaching `/bin/kill`.
pub(super) fn terminate_with(
    entry: &mut RegisteredChild,
    stop: impl FnOnce(&mut Child, Option<u32>) -> String,
) -> String {
    terminate_checked(entry, check_leader_identity, stop)
}

/// Stops `entry` only after `check` confirms the leader still owns its ID.
///
/// The check runs immediately before signalling because another reaper can
/// release the leader's PID without updating the registry's reaped flag. A
/// lost identity refuses both group and direct-child signals and stores a
/// survivor warning.
pub(super) fn terminate_checked(
    entry: &mut RegisteredChild,
    check: impl FnOnce(&mut Child) -> LeaderCheck,
    stop: impl FnOnce(&mut Child, Option<u32>) -> String,
) -> String {
    if entry.terminated {
        return entry.stop_note.clone().unwrap_or_default();
    }
    if entry.release.is_lost() {
        return mark_identity_lost(entry);
    }
    if entry.release.is_released() {
        return finish_released(entry);
    }
    if check(&mut entry.child) == LeaderCheck::Lost {
        return mark_identity_lost(entry);
    }
    apply_stop(entry, stop)
}

/// Finalizes a termination whose leader identity was already released.
fn finish_released(entry: &mut RegisteredChild) -> String {
    entry.terminated = true;
    #[cfg(unix)]
    if entry.pgid.is_some() && entry.stop_note.is_none() {
        entry.stop_note = Some(String::from(GROUP_UNREAPED_WARNING));
    }
    entry.stop_note.clone().unwrap_or_default()
}

/// Signals the child after a verified identity and records the outcome.
fn apply_stop(
    entry: &mut RegisteredChild,
    stop: impl FnOnce(&mut Child, Option<u32>) -> String,
) -> String {
    #[cfg(unix)]
    let stop_note = stop(&mut entry.child, entry.pgid);
    #[cfg(not(unix))]
    let stop_note = stop(&mut entry.child, None);
    entry.terminated = true;
    entry.exited = true;
    // `kill_tree` waits for the child, so its status is cached for the
    // runner's later read.
    if entry.exit_status.is_none() {
        entry.exit_status = entry.child.try_wait().ok().flatten();
    }
    entry.release = LeaderRelease::Reaped;
    if !stop_note.is_empty() {
        entry.stop_note = Some(stop_note.clone());
    }
    stop_note
}
