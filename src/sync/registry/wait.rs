//! Waiting on a registered child and classifying its exit.
//!
//! Kept apart from spawning and termination so the wait loop and its error
//! classification stay one reviewable unit. Everything here needs the
//! registry's private state, so the module lives inside `registry` rather than
//! beside it.

use std::{
    io,
    process::{Child, ExitStatus},
    thread,
};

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
/// The entry is kept after the child exits, so cancellation can still reach a
/// descendant that holds the output pipes; the runner removes it once those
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
        if registered.reaped {
            return Ok(registered.exit_status);
        }
        match observe_exit(&mut registered.child) {
            Ok(Some(observed)) => {
                registered.exited = true;
                registered.exit_status = Some(observed.status);
                if observed.reaped {
                    registered.reaped = true;
                }
                return Ok(Some(observed.status));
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

/// An exit observation and whether observing it also reaped the child.
struct ObservedExit {
    /// Exit status the provider reported.
    status: ExitStatus,
    /// Whether the child was reaped by the observation.
    reaped: bool,
}

/// Observes whether `child` has exited without releasing its process-group ID
/// where the platform supports `waitid(WNOWAIT)`.
#[cfg(all(
    unix,
    not(any(
        target_os = "cygwin",
        target_os = "horizon",
        target_os = "openbsd",
        target_os = "redox",
        target_os = "wasi"
    ))
))]
fn observe_exit(child: &mut Child) -> io::Result<Option<ObservedExit>> {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

    let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    let Some(status) = waitid(WaitId::Pid(Pid::from_child(child)), options)? else {
        return Ok(None);
    };
    Ok(Some(ObservedExit {
        status: waitid_exit_status(status),
        reaped: false,
    }))
}

/// Converts a `waitid` status into an `ExitStatus`.
#[cfg(all(
    unix,
    not(any(
        target_os = "cygwin",
        target_os = "horizon",
        target_os = "openbsd",
        target_os = "redox",
        target_os = "wasi"
    ))
))]
fn waitid_exit_status(status: rustix::process::WaitIdStatus) -> ExitStatus {
    use std::os::unix::process::ExitStatusExt as _;

    let raw = status.exit_status().map_or_else(
        || {
            status
                .terminating_signal()
                .map_or(0, |signal| signal | if status.dumped() { 0x80 } else { 0 })
        },
        |code| (code & 0xff) << 8,
    );
    ExitStatus::from_raw(raw)
}

/// Observes whether `child` has exited on platforms without a non-reaping wait.
///
/// These platforms have no safe way to keep the group ID reserved after an
/// exit is observed, so the observation reaps the child and later group
/// signalling is refused with a survivor warning.
#[cfg(not(all(
    unix,
    not(any(
        target_os = "cygwin",
        target_os = "horizon",
        target_os = "openbsd",
        target_os = "redox",
        target_os = "wasi"
    ))
)))]
fn observe_exit(child: &mut Child) -> io::Result<Option<ObservedExit>> {
    Ok(child.try_wait()?.map(|status| ObservedExit {
        status,
        reaped: true,
    }))
}
