//! Identity-pinned termination of registered children.
//!
//! A leader's PID and process-group ID may be reused once another reaper or
//! automatic child reaping collects it. Linux registrations pin the original
//! leader with a pidfd and signal through that pin, so group and direct-child
//! signals keep referring to the original leader even if the leader is reaped
//! before delivery. Without a pin, signalling is refused and the note reports
//! that a descendant may remain alive.

use std::process::Child;

use mriya_process_group::PinnedLeader;

#[cfg(unix)]
use super::super::types::GROUP_UNREAPED_WARNING;
use super::{
    super::types::{StopOutcome, process_kill_tree},
    LeaderRelease,
    RegisteredChild,
    identity::{LeaderCheck, check_leader_identity},
    mark_identity_lost,
};

/// Stops `entry`'s child, and its whole process group when it leads one.
///
/// A pinned leader is signalled through its pidfd, which keeps the original
/// process and process group reserved through delivery even when the identity
/// check reports it lost. If the leader has no pin, signalling is refused and
/// the note carries a survivor warning.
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
    terminate_checked(entry, check_leader_identity, stop)
}

/// Stops `entry` only when its leader identity is pinned for delivery.
///
/// On Linux a pidfd pinned at registration keeps the original leader and its
/// process group reserved even if another reaper has already collected the
/// leader, so that path signals safely through the pin after checking the
/// identity. Without a pin there is no guarantee that a successful check is
/// still true when the signal is delivered, so both the group and direct-child
/// signals are refused and a survivor warning is stored. Existing release or
/// wait-failure states are preserved as their own warnings.
pub(super) fn terminate_checked(
    entry: &mut RegisteredChild,
    check: impl FnOnce(&mut Child) -> LeaderCheck,
    stop: impl FnOnce(&mut Child, Option<u32>, Option<&PinnedLeader>) -> StopOutcome,
) -> String {
    if entry.terminated {
        return entry.stop_note.clone().unwrap_or_default();
    }
    if entry.pin.is_none() {
        return refuse_unpinned(entry, check);
    }
    let _verified = check(&mut entry.child);
    apply_stop(entry, stop)
}

/// Refuses a signal when no pinned identity reserves the leader.
///
/// A released or lost identity keeps its more specific warning; a leader that
/// still looks present passes `check` but is still refused because the check
/// cannot reserve it through signal delivery.
fn refuse_unpinned(
    entry: &mut RegisteredChild,
    check: impl FnOnce(&mut Child) -> LeaderCheck,
) -> String {
    if entry.release.is_lost() {
        return mark_identity_lost(entry);
    }
    if entry.release.is_released() {
        return finish_released(entry);
    }
    let _verified = check(&mut entry.child);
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
