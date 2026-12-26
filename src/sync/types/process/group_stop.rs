//! Guarded process-group signalling for bounded and cancelled commands.
//!
//! A numeric process-group ID is only safe while its leader still reserves it.
//! Linux pidfds reserve the original leader through group and direct-child
//! signalling, even when another reaper or automatic child reaping collects the
//! leader. Without a pinned identity the signal is refused and the stop note
//! carries a survivor warning.
//!
//! The numeric `/bin/kill` path remains guarded by `mriya_process_group`'s
//! `SignallableGroup`; both it and the pidfd path live in that crate, so
//! `tests/process_group_boundary.rs` keeps every signal path in one place.

#[cfg(not(unix))]
use std::process::Child;
#[cfg(unix)]
use std::{io, process::Child};

use mriya_process_group::PinnedLeader;
#[cfg(unix)]
use mriya_process_group::SignallableGroup;

/// Note reported when a group may have survived because its leader was already
/// reaped and the group ID could have been reused.
#[cfg(unix)]
pub(in crate::sync) const GROUP_UNREAPED_WARNING: &str = concat!(
    " (the leader was already reaped, so its process group ID may have been ",
    "reused; a descendant may remain alive)"
);

/// Note reported when ownership of the leader could not be established, so
/// neither its process group nor its direct process ID was signalled.
pub(in crate::sync) const LEADER_IDENTITY_LOST_WARNING: &str = concat!(
    " (the leader's identity could not be verified, so neither its process ",
    "group nor its process ID was signalled; a descendant may remain alive)"
);

/// Note reported when a pinned leader's process group cannot be signalled
/// because the kernel refuses the process-group flag.
#[cfg(unix)]
pub(in crate::sync) const GROUP_PIN_UNSUPPORTED_WARNING: &str = concat!(
    " (the leader's process group could not be signalled through its pinned ",
    "identity; a descendant may remain alive)"
);

/// The outcome of one process-tree stop attempt.
///
/// A failed direct kill must not be mistaken for a completed stop: the note
/// reports the survivor warning, and `reaped` is true only when the leader
/// child was actually collected. An unreaped leader stays registered so a
/// later sweep can retry the stop and keep its warning.
#[derive(Debug, Eq, PartialEq)]
pub(in crate::sync) struct StopOutcome {
    /// Survivor warning for the caller; empty when the stop was clean.
    pub(in crate::sync) note: String,
    /// Whether the leader child was actually reaped by this attempt.
    pub(in crate::sync) reaped: bool,
}

/// Stops a bounded child and every descendant that stayed in its group.
///
/// A pinned leader is signalled through its pidfd: the group flag resolves the
/// original process group from the pinned leader rather than from a numeric
/// ID, so an external reaper cannot make the signal reach a replacement group.
/// Without a pin the signal is refused and the note carries a survivor
/// warning; only a child that has already exited is reaped.
#[cfg(unix)]
pub(in crate::sync) fn kill_tree(
    child: &mut Child,
    group: Option<u32>,
    pin: Option<&PinnedLeader>,
) -> StopOutcome {
    let Some(pinned) = pin else {
        return stop_unpinned(child);
    };
    stop_pinned_tree(child, group, pinned, stop_pinned_group)
}

/// Refuses to signal on platforms without process groups or pidfds.
#[cfg(not(unix))]
pub(in crate::sync) fn kill_tree(
    child: &mut Child,
    _group: Option<u32>,
    _pin: Option<&PinnedLeader>,
) -> StopOutcome {
    let reaped = child.try_wait().ok().flatten().is_some();
    StopOutcome {
        note: String::from(LEADER_IDENTITY_LOST_WARNING),
        reaped,
    }
}

/// [`kill_tree`] with the group signaller supplied by the caller.
///
/// Tests drive this with a real child, a pinned leader, and a recording
/// signaller, so the whole stop sequence, including refusal notes, is checked
/// without ever running `/bin/kill`. Passing no pin exercises the fallback
/// refusal path.
#[cfg(all(test, unix))]
pub(in crate::sync) fn stop_tree(
    child: &mut Child,
    group: Option<u32>,
    pin: Option<&PinnedLeader>,
    signal: impl FnOnce(SignallableGroup) -> io::Result<()>,
) -> StopOutcome {
    let Some(pinned) = pin else {
        return stop_unpinned_with_group(child, group);
    };
    stop_pinned_tree(child, group, pinned, |_child, requested, _pin| {
        stop_injected_group(requested, signal)
    })
}

/// Stops the pinned group through `group_signal` and then the pinned leader.
///
/// Both real and injected paths share this sequence so refusal notes and the
/// direct-child stop cannot drift between them.
#[cfg(unix)]
fn stop_pinned_tree(
    child: &mut Child,
    group: Option<u32>,
    pin: &PinnedLeader,
    group_signal: impl FnOnce(&Child, Option<u32>, &PinnedLeader) -> String,
) -> StopOutcome {
    let group_note = group_signal(child, group, pin);
    let direct = stop_pinned_leader(child, pin);
    StopOutcome {
        note: combine_notes(group_note, direct.note),
        reaped: direct.reaped,
    }
}

/// Refuses to signal an unpinned leader and reports a survivor warning.
#[cfg(unix)]
fn stop_unpinned(child: &mut Child) -> StopOutcome {
    // Reaping an already-exited child is safe; never block on a live child or
    // signal an identity that is no longer reserved.
    let reaped = child.try_wait().ok().flatten().is_some();
    StopOutcome {
        note: String::from(LEADER_IDENTITY_LOST_WARNING),
        reaped,
    }
}

/// Refuses an unpinned leader while still reporting an invalid group ID.
#[cfg(all(test, unix))]
fn stop_unpinned_with_group(child: &mut Child, group: Option<u32>) -> StopOutcome {
    let group_note = group
        .and_then(|requested| {
            SignallableGroup::new(requested)
                .is_none()
                .then_some(requested)
        })
        .map_or_else(String::new, refusal_note);
    let direct = stop_unpinned(child);
    StopOutcome {
        note: combine_notes(group_note, direct.note),
        reaped: direct.reaped,
    }
}

/// Validates `group`, then hands an admitted group to the injected signaller.
#[cfg(all(test, unix))]
fn stop_injected_group(
    group: Option<u32>,
    signal: impl FnOnce(SignallableGroup) -> io::Result<()>,
) -> String {
    let Some(requested) = group else {
        return String::new();
    };
    let Some(admitted) = SignallableGroup::new(requested) else {
        return refusal_note(requested);
    };
    match signal(admitted) {
        Ok(()) => String::new(),
        Err(err) => format!(" (could not stop the process group: {err})"),
    }
}

/// Stops the pinned leader's process group through its spawn-time pidfd.
#[cfg(unix)]
fn stop_pinned_group(child: &Child, group: Option<u32>, pin: &PinnedLeader) -> String {
    let Some(requested) = group else {
        return String::new();
    };
    if SignallableGroup::new(requested).is_none() {
        return refusal_note(requested);
    }
    match pin.kill_group(child) {
        Ok(()) => String::new(),
        Err(err) if err.kind() == io::ErrorKind::InvalidInput => {
            String::from(GROUP_PIN_UNSUPPORTED_WARNING)
        }
        Err(err) => format!(" (could not stop the process group: {err})"),
    }
}

/// Stops the pinned leader itself and reaps it when it is gone.
///
/// A successful direct kill keeps the normal blocking reap. A failed direct
/// kill is a failed stop: the child may still be running, so the attempt only
/// performs a non-blocking `try_wait` and never holds a caller's lock while
/// waiting for it.
#[cfg(unix)]
fn stop_pinned_leader(child: &mut Child, pin: &PinnedLeader) -> StopOutcome {
    match pin.kill_leader() {
        Ok(()) => {
            // An ECHILD wait means another reaper already collected the leader;
            // through a pinned pidfd that still proves the identity is gone.
            let reaped = match child.wait() {
                Ok(_) => true,
                Err(error)
                    if error.raw_os_error() == Some(rustix::io::Errno::CHILD.raw_os_error()) =>
                {
                    true
                }
                Err(_) => child.try_wait().ok().flatten().is_some(),
            };
            StopOutcome {
                note: String::new(),
                reaped,
            }
        }
        Err(err) => {
            let reaped = child.try_wait().ok().flatten().is_some();
            StopOutcome {
                note: format!(" (could not stop the process ID: {err})"),
                reaped,
            }
        }
    }
}

/// Returns the refusal note for a non-ordinary group ID.
#[cfg(unix)]
fn refusal_note(requested: u32) -> String {
    format!(" (refused to signal process group {requested}: not an ordinary group ID)")
}

/// Joins two non-empty stop notes without losing either.
#[cfg(unix)]
fn combine_notes(first: String, second: String) -> String {
    if first.is_empty() {
        return second;
    }
    if second.is_empty() {
        return first;
    }
    format!("{first}{second}")
}

/// Applies the group-ID guard, then hands an admitted group to `signal`.
///
/// `signal` accepts only a [`SignallableGroup`], which nothing outside the
/// `mriya-process-group` crate can construct without the guard. Tests pass a
/// recording signaller here, so none of them reaches `/bin/kill` with a
/// refused ID.
#[cfg(all(test, unix))]
pub(super) fn stop_group(
    group: Option<u32>,
    signal: impl FnOnce(SignallableGroup) -> io::Result<()>,
) -> String {
    stop_injected_group(group, signal)
}
