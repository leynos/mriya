//! Identity-pinned termination of registered children.
//!
//! A leader's PID and process-group ID may be reused once another reaper or
//! automatic child reaping collects it. Linux registrations pin the original
//! leader with a pidfd bound to the spawn-time identity and signal through
//! that pin, so group and direct-child signals keep referring to the original
//! leader even if the leader is reaped before delivery. Without a pin,
//! signalling is refused and the note reports that a descendant may remain
//! alive.

use std::process::Child;

use mriya_process_group::PinnedLeader;

#[cfg(unix)]
use super::super::types::GROUP_UNREAPED_WARNING;
use super::{
    super::types::{StopOutcome, process_kill_tree},
    LeaderRelease,
    RegisteredChild,
    lock_registry,
    prune_retained_children,
    reap::mark_identity_lost,
};

/// Stops `entry`'s child, and its whole process group when it leads one.
///
/// A pinned leader is signalled through its pidfd, which keeps the original
/// process and process group reserved through delivery even when another
/// reaper has released the leader's numeric identity. If the leader has no
/// pin, signalling is refused and the note carries a survivor warning.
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
/// Tests inject a recording stopper so they can prove no signal is sent when
/// the leader identity is not pinned, without reaching `/bin/kill`.
pub(super) fn terminate_with(
    entry: &mut RegisteredChild,
    stop: impl FnOnce(&mut Child, Option<u32>, Option<&PinnedLeader>) -> StopOutcome,
) -> String {
    if entry.terminated {
        return entry.stop_note.clone().unwrap_or_default();
    }
    if entry.pin.is_none() {
        return refuse_unpinned(entry);
    }
    apply_stop(entry, stop)
}

/// Refuses a signal when no pinned identity reserves the leader.
///
/// A released or lost identity keeps its more specific warning; a held leader
/// without a pin cannot be reserved through signal delivery, so it is refused
/// and marked lost with a survivor warning.
fn refuse_unpinned(entry: &mut RegisteredChild) -> String {
    if entry.release.is_lost() {
        return mark_identity_lost(entry);
    }
    if entry.release.is_released() {
        return finish_released(entry);
    }
    mark_identity_lost(entry)
}

/// Finalizes a termination whose unpinned leader identity was released.
fn finish_released(entry: &mut RegisteredChild) -> String {
    entry.terminated = true;
    #[cfg(unix)]
    if entry.pgid.is_some() && entry.stop_note.is_none() {
        entry.stop_note = Some(String::from(GROUP_UNREAPED_WARNING));
    }
    entry.stop_note.clone().unwrap_or_default()
}

/// Signals the child after an established identity and records the outcome.
///
/// A stop that did not reap the leader leaves the registration live: the
/// child may still be running, so the release and termination flags stay
/// unreleased and a later sweep retries the stop. A warning from either
/// attempt stays stored, so a later successful sweep cannot lose it.
fn apply_stop(
    entry: &mut RegisteredChild,
    stop: impl FnOnce(&mut Child, Option<u32>, Option<&PinnedLeader>) -> StopOutcome,
) -> String {
    #[cfg(unix)]
    let outcome = stop(&mut entry.child, entry.pgid, entry.pin.as_ref());
    #[cfg(not(unix))]
    let outcome = stop(&mut entry.child, None, entry.pin.as_ref());
    if outcome.reaped {
        entry.terminated = true;
        entry.exited = true;
        // `kill_tree` waits for the child when it can signal it, so its status
        // is cached for the runner's later read.
        if entry.exit_status.is_none() {
            entry.exit_status = entry.child.try_wait().ok().flatten();
        }
        entry.release = LeaderRelease::Reaped;
    }
    if !outcome.note.is_empty() && entry.stop_note.is_none() {
        entry.stop_note = Some(outcome.note);
    }
    entry.stop_note.clone().unwrap_or_default()
}

/// Terminates the registered child `id`, if it is still registered.
///
/// Returns the cleanup note for any earlier termination of the same child, or
/// an empty string when the registration is gone or was never terminated. The
/// caller uses this to compose the result after cancellation swept the child:
/// the note belongs to the run even when a signal path produced it.
pub(in crate::sync) fn terminate_registered_child(id: u64) -> String {
    let mut registry = lock_registry();
    let note = registry
        .children
        .iter_mut()
        .find(|entry| entry.id == id)
        .map_or_else(String::new, terminate);
    prune_retained_children(&mut registry);
    note
}

/// Terminates the pinned registered child `id` for a repeated signal.
///
/// Returns `false` when no registration with `id` is present or the entry
/// carries no spawn-time pin, so an unpinned child is refused rather than
/// signalled by its numeric process-group ID.
pub(crate) fn terminate_pinned_child(id: u64) -> bool {
    let mut registry = lock_registry();
    let Some(entry) = registry.children.iter_mut().find(|entry| entry.id == id) else {
        return false;
    };
    if entry.pin.is_none() {
        return false;
    }
    drop(terminate(entry));
    prune_retained_children(&mut registry);
    true
}

/// Reports whether cancellation was requested for `scope`.
///
/// Streaming runners consult this while draining a child's inherited output
/// pipes: once the scope is cancelled, a descendant that still holds a pipe
/// must not keep the caller inside the drain forever.
pub(in crate::sync) fn scope_cancelled(scope: Option<u64>) -> bool {
    lock_registry().cancelled_scopes.contains(&scope)
}

/// Reports whether `scope` has a registered child whose leader exit has been
/// observed.
///
/// Tests use this to synchronize cancellation with the exited-leader branch:
/// the marker a descendant writes proves it started, while this query proves
/// the registry has observed the leader exit.
#[cfg(test)]
pub(in crate::sync) fn scope_has_exited_child(scope: Option<u64>) -> bool {
    lock_registry()
        .children
        .iter()
        .any(|entry| entry.scope == scope && entry.exited)
}
