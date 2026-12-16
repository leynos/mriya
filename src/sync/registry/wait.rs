//! Waiting on a registered child and classifying its exit.
//!
//! Kept apart from spawning and termination so the wait loop and its error
//! classification stay one reviewable unit. Everything here needs the
//! registry's private state, so the module lives inside `registry` rather than
//! beside it.

use std::{io, process::ExitStatus, thread};

use super::{CHILD_WAIT_INTERVAL, lock_registry, terminate};

/// Waits until the registered child exits, allowing cancellation to kill it
/// meanwhile.
pub(crate) fn wait_for_registered_child(id: u64) -> io::Result<ExitStatus> {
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
pub(crate) fn is_transient_wait_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
    )
}

/// Polls the registered child once, escalating a termination that has stalled.
///
/// The entry is kept after the child is reaped, so cancellation can still reach
/// a descendant that holds the output pipes; the runner removes it once those
/// pipes are drained. A transient wait failure is retried. Any other failure
/// means the child's state is unknown, so the child is stopped through the same
/// guarded path used by cancellation and the error is returned: the entry is
/// never dropped while an unreaped child could still be running.
pub(crate) fn poll_registered_child(id: u64) -> io::Result<Option<ExitStatus>> {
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
