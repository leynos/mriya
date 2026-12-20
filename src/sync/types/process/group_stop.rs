//! Guarded process-group signalling for bounded and cancelled commands.
//!
//! Every group signal goes through `mriya_process_group`, which admits only an
//! ordinary group ID. A reaped leader's group is additionally re-checked
//! immediately before the signal, so a process-group ID reused during the
//! sweep is refused before it can be signalled.

#[cfg(unix)]
use std::io;
use std::process::Child;

#[cfg(unix)]
use mriya_process_group::{SignallableGroup, send_group_kill};

/// Note reported when a reaped leader's group cannot be proven to belong to
/// the run any more.
#[cfg(unix)]
const GROUP_REUSED_NOTE: &str = concat!(
    " (the reaped leader's process group may have been reused, ",
    "so a descendant may remain alive)"
);

/// Stops a bounded child and every descendant that stayed in its group.
///
/// The caller must invoke this only while `child` is unreaped. A zombie leader
/// keeps its process-group ID from being reused, so signalling the group here
/// cannot reach an unrelated process. Once the leader has been reaped, its
/// group ID may be reassigned and must not be signalled.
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

/// Stops a surviving process group whose leader has already been reaped.
///
/// A launcher that exits can leave a descendant holding the output pipes in the
/// launcher's group. The leader is reaped, so the group ID is free to be reused,
/// and it may only be signalled while `belongs_to_run` proves it is still this
/// run's. The proof is checked again immediately before the signal, after the
/// group ID is admitted, so an ID reused during the sweep is never signalled.
/// When the proof holds, the group is signalled through the same guarded path
/// as [`kill_tree`], without an unreaped child to kill.
///
/// # Returns
///
/// An empty string when there is nothing to do or the group was signalled. A
/// non-empty note names a group that was proven reused, found empty, or could
/// not be proven, so the caller reports that a descendant may remain alive
/// rather than claiming a clean stop.
///
/// [`kill_tree`]: self::kill_tree
#[cfg(unix)]
pub(in crate::sync) fn kill_group_of_reaped_leader(
    group: Option<u32>,
    belongs_to_run: impl Fn(u32) -> bool,
) -> String {
    stop_surviving_group(group, belongs_to_run, send_group_kill)
}

/// [`kill_group_of_reaped_leader`] with an injectable signaller.
///
/// Tests pass a recording signaller and a scripted `belongs_to_run`, so the
/// proof and the refusal note are checked without running `/bin/kill` or
/// signalling a group that may not be the run's.
#[cfg(unix)]
pub(in crate::sync) fn stop_surviving_group(
    group: Option<u32>,
    belongs_to_run: impl Fn(u32) -> bool,
    signal: impl FnOnce(SignallableGroup) -> io::Result<()>,
) -> String {
    let Some(requested) = group else {
        return String::new();
    };
    if !belongs_to_run(requested) {
        return String::from(GROUP_REUSED_NOTE);
    }
    stop_group_checked(Some(requested), belongs_to_run, signal)
}

/// Non-Unix builds create no process group, so only the child is stopped.
#[cfg(not(unix))]
pub(in crate::sync) fn kill_tree(child: &mut Child, _group: Option<u32>) -> String {
    child.kill().ok();
    child.wait().ok();
    String::new()
}

/// Non-Unix builds have no process group to stop once the leader is reaped.
#[cfg(not(unix))]
pub(in crate::sync) fn kill_group_of_reaped_leader(_group: Option<u32>) -> String { String::new() }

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
    stop_group_checked(group, |_| true, signal)
}

/// Admits the group ID, confirms the group still belongs to the run, then
/// signals it.
#[cfg(unix)]
fn stop_group_checked(
    group: Option<u32>,
    still_belongs_to_run: impl FnOnce(u32) -> bool,
    signal: impl FnOnce(SignallableGroup) -> io::Result<()>,
) -> String {
    let Some(requested) = group else {
        return String::new();
    };
    let Some(admitted) = SignallableGroup::new(requested) else {
        return format!(" (refused to signal process group {requested}: not an ordinary group ID)");
    };
    if !still_belongs_to_run(requested) {
        return String::from(GROUP_REUSED_NOTE);
    }
    match signal(admitted) {
        Ok(()) => String::new(),
        Err(err) => format!(" (could not stop the process group: {err})"),
    }
}
