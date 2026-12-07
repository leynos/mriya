//! Registry of running streaming children.
//!
//! The registry is what lets a signal terminate the children one operation
//! started, including descendants a launcher left behind. Registration and the
//! cancellation check share one lock, so a sweep cannot slip between them and
//! leave a child running.

use std::{
    io,
    process::{Child, ExitStatus},
    sync::{
        Mutex,
        MutexGuard,
        PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

use super::types::process_kill_tree;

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
///   terminated at registration.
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
        terminate(entry);
    }
}

/// Stops `entry`'s child, and its whole process group when it leads one.
///
/// The group signal goes through `mriya_process_group`, whose guard admits
/// only an ordinary group ID; a refused or absent group still stops the direct
/// child. A child already reaped is left alone, because its group ID may have
/// been reused by an unrelated process.
fn terminate(entry: &mut RegisteredChild) {
    if entry.reaped {
        return;
    }
    #[cfg(unix)]
    process_kill_tree(&mut entry.child, entry.pgid);
    #[cfg(not(unix))]
    process_kill_tree(&mut entry.child, None);
    // `kill_tree` reaps the child, so its status is cached for the runner's
    // next `try_wait`.
    entry.reaped = true;
}

/// Terminates the registered child `id`, if it is still registered.
pub(super) fn terminate_registered_child(id: u64) {
    let mut registry = lock_registry();
    if let Some(entry) = registry.children.iter_mut().find(|entry| entry.id == id) {
        terminate(entry);
    }
}

/// Returns the process group a freshly spawned `child` leads, if any.
#[cfg(unix)]
fn spawned_group(child: &Child) -> Option<GroupId> { Some(child.id()) }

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
        spawned_group(&child)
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
    });
    (id, cancelled)
}

/// Removes the registration `id`, if it is still present.
fn deregister_child(id: u64) { lock_registry().children.retain(|entry| entry.id != id); }

/// Waits until the registered child exits, allowing cancellation to kill it
/// meanwhile.
pub(super) fn wait_for_registered_child(id: u64) -> io::Result<ExitStatus> {
    loop {
        if let Some(status) = poll_registered_child(id)? {
            return Ok(status);
        }
        thread::sleep(CHILD_WAIT_INTERVAL);
    }
}

/// Polls the registered child once, escalating a termination that has stalled.
///
/// The entry is kept after the child is reaped, so cancellation can still reach
/// a descendant that holds the output pipes; [`deregister_child`] removes it
/// once those pipes are drained. A wait failure removes the entry instead: the
/// child's state is then unknown, and a later signal must not act on it.
pub(super) fn poll_registered_child(id: u64) -> io::Result<Option<ExitStatus>> {
    let mut registry = lock_registry();
    let Some(registered) = registry.children.iter_mut().find(|entry| entry.id == id) else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "streaming child disappeared from the registry",
        ));
    };
    let observed = registered.child.try_wait();
    match observed {
        Ok(Some(status)) => {
            registered.reaped = true;
            Ok(Some(status))
        }
        Ok(None) => Ok(None),
        Err(error) => {
            registry.children.retain(|entry| entry.id != id);
            Err(error)
        }
    }
}

/// Removes a registration when its runner leaves, however it leaves.
pub(super) struct Registration {
    /// Registration to remove.
    pub(super) id: u64,
}

impl Drop for Registration {
    fn drop(&mut self) { deregister_child(self.id); }
}
