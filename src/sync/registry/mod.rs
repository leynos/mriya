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
    process::{Child, ExitStatus},
    sync::{
        Mutex,
        MutexGuard,
        PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use mriya_process_group::PinnedLeader;

use super::types::LEADER_IDENTITY_LOST_WARNING;

/// How often a waiting runner checks whether its child has exited.
///
/// The wait polls rather than blocking so the same [`Child`] can be terminated
/// by the signal listener, which needs the registry lock the waiter would
/// otherwise hold for the whole command.
const CHILD_WAIT_INTERVAL: Duration = Duration::from_millis(10);

/// Type of a process-group identifier.
#[cfg(unix)]
type GroupId = u32;

/// How far the registry has released a leader's process identity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LeaderRelease {
    /// The leader is unreaped by this registry, so its identity is reserved.
    Held,
    /// This registry observed or performed the reap, so the identity is gone.
    Reaped,
    /// Another reaper or the kernel released the leader without this registry
    /// reaping it, so its identity may already have been reused.
    Lost,
}

impl LeaderRelease {
    /// Reports whether the leader's identity has been released.
    const fn is_released(self) -> bool { !matches!(self, Self::Held) }

    /// Reports whether the identity was lost without this registry reaping it.
    const fn is_lost(self) -> bool { matches!(self, Self::Lost) }
}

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
    /// Linux pidfd pinning the original leader, when one could be established.
    ///
    /// The pin holds a clone of the child's spawn-time pidfd, so it keeps group
    /// and direct-child signals directed at the original leader even if
    /// another reaper or automatic child reaping collects it. `None` on
    /// platforms without pidfds or when the child was not spawned with a
    /// spawn-time pidfd; signalling is then refused with a survivor warning.
    pin: Option<PinnedLeader>,
    /// Whether the leader's exit has been observed.
    ///
    /// On Unix the leader is left as an unreaped zombie after this observation,
    /// so its process-group ID stays reserved until any group signal has been
    /// delivered. The runner reaps it once its pipes are drained.
    exited: bool,
    /// Whether the leader is still held by this registry, reaped by it, or
    /// lost to another reaper.
    ///
    /// Once released, the leader's PID and process-group ID may be reused. A
    /// pinned leader is still signalled through its pidfd, which names the
    /// original group; without a pin, cancellation refuses to signal them. A
    /// lost identity additionally records that the registry did not reap the
    /// leader itself.
    release: LeaderRelease,
    /// Exit status observed by the waiter or by termination.
    exit_status: Option<ExitStatus>,
    /// Whether a termination path has already handled this child.
    terminated: bool,
    /// Group-stop note from the first termination of this child.
    ///
    /// A signal path has no caller to report to, so it stores the note here.
    /// The runner consumes it during result composition, which keeps a
    /// group-stop failure visible even when the termination came from an
    /// ordinary cancellation sweep rather than the spawn/registration race.
    stop_note: Option<String>,
    /// Whether the runner has returned while the child remained unreaped.
    ///
    /// A failed stop at the deadline leaves the child running, so dropping the
    /// runner's registration must not discard the entry: a later cancellation
    /// sweep retries the stop. Such an entry is pruned once a retry releases
    /// the leader.
    retained_after_runner: bool,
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
        // the result it returns.
        drop(terminate(entry));
    }
    prune_retained_children(&mut registry);
}

/// Marks the leader's identity as lost and stores a survivor warning.
///
/// A lost leader cannot be signalled safely: its PID or process-group ID may
/// already belong to another process. Returning the warning preserves the
/// first note so a later sweep does not lose it.
fn mark_identity_lost(entry: &mut RegisteredChild) -> String {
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
pub(super) fn complete_registered_child(id: u64) -> String {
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
                    entry.exit_status = Some(wait::waitid_exit_status(status));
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

/// Terminates the registered child `id`, if it is still registered.
///
/// Returns the cleanup note for any earlier termination of the same child, or
/// an empty string when the registration is gone or was never terminated. The
/// caller uses this to compose the result after cancellation swept the child:
/// the note belongs to the run even when a signal path produced it.
pub(super) fn terminate_registered_child(id: u64) -> String {
    let mut registry = lock_registry();
    let note = registry
        .children
        .iter_mut()
        .find(|entry| entry.id == id)
        .map_or_else(String::new, terminate);
    prune_retained_children(&mut registry);
    note
}

/// Reports whether cancellation was requested for `scope`.
///
/// Streaming runners consult this while draining a child's inherited output
/// pipes: once the scope is cancelled, a descendant that still holds a pipe
/// must not keep the caller inside the drain forever.
pub(super) fn scope_cancelled(scope: Option<u64>) -> bool {
    lock_registry().cancelled_scopes.contains(&scope)
}

/// Reports whether `scope` has a registered child whose leader exit has been
/// observed.
///
/// Tests use this to synchronize cancellation with the exited-leader branch:
/// the marker a descendant writes proves it started, while this query proves
/// the registry has observed the leader exit.
#[cfg(test)]
pub(super) fn scope_has_exited_child(scope: Option<u64>) -> bool {
    lock_registry()
        .children
        .iter()
        .any(|entry| entry.scope == scope && entry.exited)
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
    let pin = identity::pin_leader(&child);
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
        pin,
        exited: false,
        release: LeaderRelease::Held,
        exit_status: None,
        terminated: false,
        stop_note: None,
        retained_after_runner: false,
    });
    (id, cancelled)
}

mod identity;
mod lifecycle;
mod terminate;
mod wait;

pub(in crate::sync) use self::lifecycle::Registration;
#[cfg(test)]
pub(in crate::sync) use self::lifecycle::{
    deregister_child,
    registration_exists,
    registration_is_retained_unreaped,
    terminate_registered_child_with_failed_stop,
};
#[cfg(test)]
pub(super) use self::wait::poll_registered_child_with;
pub(super) use self::wait::{poll_registered_child, wait_for_registered_child};
use self::{lifecycle::prune_retained_children, terminate::terminate};

#[cfg(test)]
mod identity_tests;
#[cfg(all(test, target_os = "linux"))]
mod pid_reuse_tests;
#[cfg(all(test, target_os = "linux"))]
mod pin_tests;
#[cfg(all(test, target_os = "linux"))]
mod stop_failure_tests;
#[cfg(test)]
mod tests;
