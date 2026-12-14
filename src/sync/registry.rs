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
        // The signal path has no caller to report a group-signal note to; a
        // cancelled operation still returns through its runner's error path.
        let _stop_note = terminate(entry);
    }
}

/// Stops `entry`'s child, and its whole process group when it leads one.
///
/// The group signal goes through `mriya_process_group`, whose guard admits
/// only an ordinary group ID; a refused or absent group still stops the direct
/// child. A child already reaped is left alone, because its group ID may have
/// been reused by an unrelated process.
///
/// Returns the group signal's cleanup note, which is empty when the child was
/// already reaped or the group was signalled successfully. The caller folds a
/// non-empty note into the error it reports, so a group that could not be
/// stopped is not mistaken for a clean stop.
fn terminate(entry: &mut RegisteredChild) -> String {
    if entry.reaped {
        return String::new();
    }
    #[cfg(unix)]
    let stop_note = process_kill_tree(&mut entry.child, entry.pgid);
    #[cfg(not(unix))]
    let stop_note = process_kill_tree(&mut entry.child, None);
    // `kill_tree` reaps the child, so its status is cached for the runner's
    // next `try_wait`.
    entry.reaped = true;
    stop_note
}

/// Terminates the registered child `id`, if it is still registered.
///
/// Returns the same cleanup note [`terminate`] produces, or an empty string
/// when the registration is already gone or reaped.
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

/// Reports whether a `try_wait` failure is transient and can be retried.
///
/// `waitpid` may be interrupted by a signal handler or report that no status is
/// ready yet; neither means the child's state is unknown.
fn is_transient_wait_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
    )
}

/// Polls the registered child once, escalating a termination that has stalled.
///
/// The entry is kept after the child is reaped, so cancellation can still reach
/// a descendant that holds the output pipes; [`deregister_child`] removes it
/// once those pipes are drained. A transient wait failure is retried. Any other
/// failure means the child's state is unknown, so the child is stopped through
/// the same guarded path used by cancellation and the error is returned: the
/// entry is never dropped while an unreaped child could still be running.
pub(super) fn poll_registered_child(id: u64) -> io::Result<Option<ExitStatus>> {
    loop {
        let mut registry = lock_registry();
        let Some(registered) = registry.children.iter_mut().find(|entry| entry.id == id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "streaming child disappeared from the registry",
            ));
        };
        match registered.child.try_wait() {
            Ok(Some(status)) => {
                registered.reaped = true;
                return Ok(Some(status));
            }
            Ok(None) => return Ok(None),
            Err(error) if is_transient_wait_error(&error) => {
                drop(registry);
                thread::sleep(CHILD_WAIT_INTERVAL);
            }
            Err(error) => {
                // The leader is still unreaped, so its group ID has not been
                // reused; terminating through the crate is safe here.
                let _stop_note = terminate(registered);
                return Err(error);
            }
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

#[cfg(test)]
mod tests {
    //! Unit tests for wait-error classification and termination notes.

    use std::io;

    use rstest::rstest;

    use super::*;

    /// Only an interrupted or not-yet-ready wait can be retried safely.
    #[rstest]
    #[case::interrupted(io::ErrorKind::Interrupted, true)]
    #[case::would_block(io::ErrorKind::WouldBlock, true)]
    #[case::other(io::ErrorKind::Other, false)]
    fn only_transient_wait_errors_are_retried(#[case] kind: io::ErrorKind, #[case] expected: bool) {
        assert_eq!(is_transient_wait_error(&io::Error::from(kind)), expected);
    }

    /// A refused group is reported back to the caller, and the reaped guard
    /// makes a second termination a no-op rather than a second signal.
    #[cfg(unix)]
    #[test]
    fn a_refused_group_note_is_returned_with_the_termination() {
        use std::{os::unix::process::CommandExt as _, process::Command};

        let child = Command::new("sleep")
            .arg("120")
            .process_group(0)
            .spawn()
            .expect("the sleep child should start");
        let id = NEXT_CHILD_ID.fetch_add(1, Ordering::Relaxed);
        lock_registry().children.push(RegisteredChild {
            id,
            scope: None,
            child,
            pgid: Some(0),
            reaped: false,
        });

        let note = terminate_registered_child(id);
        assert!(
            note.contains("refused to signal process group 0"),
            "{note:?}"
        );
        assert!(
            terminate_registered_child(id).is_empty(),
            "a reaped child must never be signalled again"
        );

        deregister_child(id);
    }
}
