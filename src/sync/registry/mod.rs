//! Registry of running streaming children.
//!
//! The registry is what lets a signal terminate the children one operation
//! started, including descendants a launcher left behind. Registration and the
//! cancellation check share one lock, so a sweep cannot slip between them and
//! leave a child running.
//!
//! The registry and its identifier source are process-global by design:
//! cancellation and signal handling must reach children registered by any
//! layer of the process, and a signal handler has no operation context to
//! thread through to a per-operation registry. [`kill_active_children`] is the
//! only entry point that terminates by scope, and it takes that scope
//! explicitly, so a static sweep cannot widen beyond the operation it names.
//! The statics stay private to this module; every access goes through the
//! helpers here.

use std::{
    process::Child,
    sync::{
        Mutex,
        MutexGuard,
        PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use super::types::{process_kill_group, process_kill_tree};

/// How often a waiting runner checks whether its child has exited.
///
/// The wait polls rather than blocking so the same [`Child`] can be terminated
/// by the signal listener, which needs the registry lock the waiter would
/// otherwise hold for the whole command.
const CHILD_WAIT_INTERVAL: Duration = Duration::from_millis(10);

/// Type of a process-group identifier.
#[cfg(unix)]
type GroupId = u32;

/// A streaming child that cancellation may terminate.
#[derive(Debug)]
struct RegisteredChild {
    /// Identifier of this registration.
    id: u64,
    /// Operation scope this child belongs to.
    scope: Option<u64>,
    /// The running child process.
    child: Child,
    /// Process group the child leads, when it was isolated into one.
    ///
    /// `None` when the child shares this process's group, which happens for
    /// commands that inherit a terminal and must keep terminal control. Only
    /// Unix targets signal a process group, so the field exists only there.
    #[cfg(unix)]
    pgid: Option<GroupId>,
    /// Whether this child has been reaped.
    ///
    /// A reaped leader's group ID may be reused, so cancellation never signals
    /// it again; the runner removes the entry once its pipes are drained.
    reaped: bool,
    /// Group-stop note from the first termination of this child.
    ///
    /// A signal path has no caller to report to, so it stores the note here.
    /// The runner consumes it during result composition, which keeps a
    /// group-stop failure visible even when the termination came from an
    /// ordinary cancellation sweep rather than the spawn/registration race.
    stop_note: Option<String>,
}

/// Identifier source for registrations, unique within the process.
static NEXT_CHILD_ID: AtomicU64 = AtomicU64::new(1);

/// Streaming children and the scopes cancellation has already been requested
/// for.
///
/// Both live under one lock so registering a child and observing whether its
/// scope was cancelled are a single atomic step. With two locks, a sweep could
/// run between the check and the insertion and leave the child running.
#[derive(Debug, Default)]
struct Registry {
    /// Streaming children that are currently registered.
    children: Vec<RegisteredChild>,
    /// Operation scopes for which cancellation has already been requested.
    cancelled_scopes: Vec<Option<u64>>,
}

/// The process-wide child registry.
static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    children: Vec::new(),
    cancelled_scopes: Vec::new(),
});

/// Locks the streaming-child registry, recovering a poisoned lock.
///
/// The registry holds no invariants that a panic can corrupt beyond the list
/// itself, so losing a registration because another thread panicked would
/// leave an unkillable child; recovery keeps it usable.
fn lock_registry() -> MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Terminates the streaming children belonging to `scope`.
///
/// A child that is already gone is ignored: the registry keeps the entry until
/// its own waiter has drained the output, so a signal that races a natural exit
/// is harmless. Children registered for another operation are left alone.
///
/// # Parameters
///
/// - `scope`: the operation to terminate, as returned by
///   [`Cancellation::scope`](crate::cancel::Cancellation::scope). `None` names the unscoped runners
///   only, not every runner. The scope is also recorded, so a child registered after this call is
///   terminated at registration. There is deliberately no kill-all variant: every call names its
///   scope, so one operation's cancellation cannot reach another's children.
pub fn kill_active_children(scope: Option<u64>) {
    let mut registry = lock_registry();
    if !registry.cancelled_scopes.contains(&scope) {
        registry.cancelled_scopes.push(scope);
    }
    for entry in registry
        .children
        .iter_mut()
        .filter(|entry| entry.scope == scope)
    {
        // A signal path has no caller to report a group-signal note to, so the
        // termination stores it on the registration; the runner folds it into
        // the result it returns. A reaped leader still needs its group swept,
        // because a descendant it left behind holds the output pipes.
        if entry.reaped {
            drop(sweep_reaped_leader(entry));
        } else {
            drop(terminate(entry));
        }
    }
}

/// Stops `entry`'s child, and its whole process group when it leads one.
///
/// The group signal goes through `mriya_process_group`, whose guard admits
/// only an ordinary group ID; a refused or absent group still stops the direct
/// child.
///
/// A child that is already reaped may still have left a descendant in its
/// group, holding the output pipes. Cancellation must reach that descendant,
/// but a reaped leader no longer reserves the group ID, so the group is
/// signalled only while the process table proves the ID is still this run's
/// (see [`group_ownership`]). A group that was reused, found empty, or could
/// not be proven is never signalled, and the note reports the possible
/// survivor instead.
///
/// Returns the group signal's cleanup note, which is empty when the group was
/// signalled successfully or nothing remained to signal. The caller folds a
/// non-empty note into the error it reports, so a group that could not be
/// stopped is not mistaken for a clean stop. A note stored by an earlier
/// termination is returned unchanged, so it is not lost on a second sweep.
fn terminate(entry: &mut RegisteredChild) -> String {
    if entry.reaped {
        // A reaped leader is not signalled by an ordinary termination. The
        // cancellation sweep calls `sweep_reaped_leader` instead, so a runner
        // that merely reads its stored note never signals a group.
        return entry.stop_note.clone().unwrap_or_default();
    }
    #[cfg(unix)]
    let stop_note = process_kill_tree(&mut entry.child, entry.pgid);
    #[cfg(not(unix))]
    let stop_note = process_kill_tree(&mut entry.child, None);
    // `kill_tree` reaps the child, so its status is cached for the runner's
    // next `try_wait`.
    entry.reaped = true;
    if !stop_note.is_empty() {
        entry.stop_note = Some(stop_note.clone());
    }
    stop_note
}

/// Stops a reaped leader's surviving descendants during a cancellation sweep.
///
/// A launcher that exited can leave a descendant in its group holding the
/// output pipes. The leader is reaped, so its group ID may have been reused;
/// the group is signalled only once the process table proves it is still this
/// run's. The resulting note is stored, so the runner's later read reports a
/// possible survivor without signalling again.
fn sweep_reaped_leader(entry: &mut RegisteredChild) -> String {
    #[cfg(unix)]
    let stop_note = process_kill_group(entry.pgid, group_is_ours);
    #[cfg(not(unix))]
    let stop_note = process_kill_group(None);
    if !stop_note.is_empty() && entry.stop_note.is_none() {
        entry.stop_note = Some(stop_note.clone());
    }
    stop_note
}

/// Reports whether `pgid` still belongs to this run.
#[cfg(unix)]
fn group_is_ours(pgid: u32) -> bool { group::group_ownership(pgid) == group::GroupOwnership::Ours }

/// Terminates the registered child `id`, if it is still registered.
///
/// Returns the cleanup note for any earlier termination of the same child, or
/// an empty string when the registration is gone or was never terminated. The
/// caller uses this to compose the result after cancellation swept the child:
/// the note belongs to the run even when a signal path produced it.
pub(super) fn terminate_registered_child(id: u64) -> String {
    let mut registry = lock_registry();
    registry
        .children
        .iter_mut()
        .find(|entry| entry.id == id)
        .map_or_else(String::new, terminate)
}

/// Reports whether cancellation was requested for `scope`.
///
/// Streaming runners consult this while draining a child's inherited output
/// pipes: once the scope is cancelled, a descendant that still holds a pipe
/// must not keep the caller inside the drain forever.
pub(super) fn scope_cancelled(scope: Option<u64>) -> bool {
    lock_registry().cancelled_scopes.contains(&scope)
}

/// Reports whether `scope` has a registered child whose leader is reaped.
///
/// Tests use this to synchronize cancellation with the reaped-leader branch:
/// the marker a descendant writes proves it started, while this query proves
/// the registry has observed the leader exit.
#[cfg(test)]
pub(super) fn scope_has_reaped_child(scope: Option<u64>) -> bool {
    lock_registry()
        .children
        .iter()
        .any(|entry| entry.scope == scope && entry.reaped)
}

/// Returns the process group a freshly spawned `child` leads.
#[cfg(unix)]
fn spawned_group(child: &Child) -> GroupId { child.id() }

/// Reports whether a child should be given its own process group.
///
/// A command that inherits a terminal must stay in the terminal's foreground
/// group: a child moved out of it stops with `SIGTTIN` on its first read from
/// standard input. Every other command gets its own group so cancellation can
/// terminate the descendants it started as well.
#[cfg(unix)]
pub(super) fn should_isolate_group() -> bool {
    use std::io::IsTerminal as _;

    !std::io::stdin().is_terminal()
}

/// Registers `child` so a signal can terminate it.
///
/// Returns the registration id and whether cancellation had already been
/// requested for `scope`. The caller kills and reaps the child in that case
/// instead of entering the normal wait.
pub(super) fn register_child(scope: Option<u64>, child: Child, isolated: bool) -> (u64, bool) {
    let id = NEXT_CHILD_ID.fetch_add(1, Ordering::Relaxed);
    let mut registry = lock_registry();
    let cancelled = registry.cancelled_scopes.contains(&scope);
    #[cfg(unix)]
    let pgid = if isolated {
        Some(spawned_group(&child))
    } else {
        None
    };
    #[cfg(not(unix))]
    let _ = isolated;
    registry.children.push(RegisteredChild {
        id,
        scope,
        child,
        #[cfg(unix)]
        pgid,
        reaped: false,
        stop_note: None,
    });
    (id, cancelled)
}

/// Removes the registration `id`, if it is still present.
fn deregister_child(id: u64) { lock_registry().children.retain(|entry| entry.id != id); }

#[cfg(unix)]
mod group;
mod wait;

pub(super) use wait::{poll_registered_child, wait_for_registered_child};

#[cfg(test)]
mod tests;

/// Removes a registration when its runner leaves, however it leaves.
pub(super) struct Registration {
    /// Registration to remove.
    pub(super) id: u64,
}

impl Drop for Registration {
    fn drop(&mut self) { deregister_child(self.id); }
}
