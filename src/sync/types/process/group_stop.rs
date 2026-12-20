//! Guarded process-group signalling for bounded and cancelled commands.
//!
//! Every group signal goes through `mriya_process_group`, which admits only an
//! ordinary group ID. Callers must keep the group's leader unreaped until the
//! signal has been delivered: a live or zombie leader reserves the group ID,
//! so the group cannot have been reused by an unrelated process while it is
//! signalled.

#[cfg(unix)]
use std::io;
use std::process::Child;

#[cfg(unix)]
use mriya_process_group::{SignallableGroup, send_group_kill};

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

/// Stops a bounded child and every descendant that stayed in its group.
///
/// The caller must invoke this only while `child` is unreaped. A live or zombie
/// leader keeps its process-group ID from being reused, so signalling the group
/// here cannot reach an unrelated process.
///
/// Returns why the group could not be signalled, if it could not. The direct
/// child is killed either way, so the attempt still returns at its deadline.
/// The group signal is sent by `mriya_process_group::send_group_kill`, the
/// only code in the workspace allowed to signal a process; see
/// `tests/process_group_boundary.rs`.
#[cfg(unix)]
pub(in crate::sync) fn kill_tree(child: &mut Child, group: Option<u32>) -> String {
    stop_tree(child, group, send_group_kill)
}

/// [`kill_tree`] with the group signaller supplied by the caller.
///
/// Tests drive this with a real child and a recording signaller, so the whole
/// stop sequence, including the refusal note, is checked without ever running
/// `/bin/kill`.
#[cfg(unix)]
pub(in crate::sync) fn stop_tree(
    child: &mut Child,
    group: Option<u32>,
    signal: impl FnOnce(SignallableGroup) -> io::Result<()>,
) -> String {
    let stop_note = stop_group(group, signal);
    child.kill().ok();
    child.wait().ok();
    stop_note
}

/// Non-Unix builds create no process group, so only the child is stopped.
#[cfg(not(unix))]
pub(in crate::sync) fn kill_tree(child: &mut Child, _group: Option<u32>) -> String {
    child.kill().ok();
    child.wait().ok();
    String::new()
}

/// Applies the group-ID guard, then hands an admitted group to `signal`.
///
/// `signal` accepts only a [`SignallableGroup`], which nothing outside the
/// `mriya-process-group` crate can construct without the guard. Tests pass a
/// recording signaller here, so none of them reaches `/bin/kill` with a
/// refused ID.
#[cfg(unix)]
pub(super) fn stop_group(
    group: Option<u32>,
    signal: impl FnOnce(SignallableGroup) -> io::Result<()>,
) -> String {
    let Some(requested) = group else {
        return String::new();
    };
    let Some(admitted) = SignallableGroup::new(requested) else {
        return format!(" (refused to signal process group {requested}: not an ordinary group ID)");
    };
    match signal(admitted) {
        Ok(()) => String::new(),
        Err(err) => format!(" (could not stop the process group: {err})"),
    }
}
