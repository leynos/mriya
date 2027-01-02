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

use mriya_process_group::PinnedLeader;

use super::{
    CHILD_WAIT_INTERVAL,
    LeaderRelease,
    RegisteredChild,
    lock_registry,
    reap::mark_identity_lost,
    terminate::terminate,
};

/// A failed wait together with any survivor warning from refusing to signal.
#[derive(Debug)]
pub(in crate::sync) struct WaitFailure {
    /// Original error that ended the wait.
    pub(in crate::sync) error: io::Error,
    /// Warning stored when the leader's identity could not be established.
    pub(in crate::sync) stop_note: String,
}

/// Waits until the registered child exits, allowing cancellation to kill it
/// meanwhile.
pub(crate) fn wait_for_registered_child(id: u64) -> Result<ExitStatus, WaitFailure> {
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

/// Polls the registered child once.
///
/// The entry is kept after the child exits, so cancellation can still reach a
/// descendant that holds the output pipes; the runner removes it once those
/// pipes are drained. A transient wait failure is retried. Any other failure
/// is returned unchanged. When a pidfd pins the leader, the pinned stop still
/// cleans up the original group and direct child safely; without a pin,
/// signalling is refused with a survivor warning. The entry is never dropped
/// while an unreaped child could still be running.
pub(crate) fn poll_registered_child(id: u64) -> Result<Option<ExitStatus>, WaitFailure> {
    poll_registered_child_with(id, observe_exit)
}

/// [`poll_registered_child`] with its wait operation supplied for tests.
///
/// The injected wait lets tests exercise an externally reaped leader and an
/// `ECHILD` failure deterministically without relying on a real reaper race.
pub(in crate::sync) fn poll_registered_child_with(
    id: u64,
    mut observe: impl FnMut(&mut Child, Option<&PinnedLeader>) -> io::Result<Option<ObservedExit>>,
) -> Result<Option<ExitStatus>, WaitFailure> {
    loop {
        match poll_once(id, &mut observe)? {
            WaitPoll::Exited(status) => return Ok(Some(status)),
            WaitPoll::Pending => return Ok(None),
            WaitPoll::Retry => thread::sleep(CHILD_WAIT_INTERVAL),
        }
    }
}

/// Outcome of one registration poll.
enum WaitPoll {
    /// The leader exited with this status.
    Exited(ExitStatus),
    /// The leader has not exited yet.
    Pending,
    /// A transient wait error interrupted the poll, so it should be retried.
    Retry,
}

/// Polls `id` once while holding the registry lock for the observation only.
fn poll_once(
    id: u64,
    observe: &mut impl FnMut(&mut Child, Option<&PinnedLeader>) -> io::Result<Option<ObservedExit>>,
) -> Result<WaitPoll, WaitFailure> {
    let mut registry = lock_registry();
    let Some(registered) = registry.children.iter_mut().find(|entry| entry.id == id) else {
        return Err(WaitFailure {
            error: io::Error::new(
                io::ErrorKind::NotFound,
                "streaming child disappeared from the registry",
            ),
            stop_note: String::new(),
        });
    };
    if registered.release.is_released() {
        return released_outcome(registered);
    }
    let pin = registered.pin.as_ref();
    match observe(&mut registered.child, pin) {
        Ok(Some(observed)) => Ok(WaitPoll::Exited(record_observed(registered, &observed))),
        Ok(None) => Ok(WaitPoll::Pending),
        Err(error) if is_transient_wait_error(&error) => Ok(WaitPoll::Retry),
        Err(error) => {
            // The wait failure does not prove the leader is still the process
            // that was registered: another reaper may have released its PID
            // or automatic reaping may be in effect. A pinned identity still
            // reserves the original group and direct child, so it is stopped
            // through that pin; without one, refuse to signal. Either way the
            // original wait error is preserved.
            let stop_note = if registered.pin.is_some() {
                terminate(registered)
            } else {
                mark_identity_lost(registered)
            };
            Err(WaitFailure { error, stop_note })
        }
    }
}

/// Reports the outcome for a registration whose leader identity was released.
fn released_outcome(registered: &RegisteredChild) -> Result<WaitPoll, WaitFailure> {
    if let Some(status) = registered.exit_status {
        return Ok(WaitPoll::Exited(status));
    }
    Err(WaitFailure {
        error: io::Error::other(
            "the leader's completion was not observed before its registration was reaped",
        ),
        stop_note: registered.stop_note.clone().unwrap_or_default(),
    })
}

/// Records an observed exit and returns its status.
const fn record_observed(registered: &mut RegisteredChild, observed: &ObservedExit) -> ExitStatus {
    registered.exited = true;
    registered.exit_status = Some(observed.status);
    if observed.reaped {
        registered.release = LeaderRelease::Reaped;
    }
    observed.status
}

/// An exit observation and whether observing it also reaped the child.
#[derive(Debug)]
pub(in crate::sync) struct ObservedExit {
    /// Exit status the provider reported.
    pub(in crate::sync) status: ExitStatus,
    /// Whether the child was reaped by the observation.
    pub(in crate::sync) reaped: bool,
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
fn observe_exit(child: &mut Child, pin: Option<&PinnedLeader>) -> io::Result<Option<ObservedExit>> {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

    let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    #[cfg(target_os = "linux")]
    let observed = {
        let id = pin.map_or_else(
            || WaitId::Pid(Pid::from_child(child)),
            |pinned| WaitId::PidFd(pinned.as_fd()),
        );
        waitid(id, options)?
    };
    #[cfg(not(target_os = "linux"))]
    let observed = {
        let _ = pin;
        waitid(WaitId::Pid(Pid::from_child(child)), options)?
    };
    let Some(status) = observed else {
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
pub(super) fn waitid_exit_status(status: rustix::process::WaitIdStatus) -> ExitStatus {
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
fn observe_exit(
    child: &mut Child,
    _pin: Option<&PinnedLeader>,
) -> io::Result<Option<ObservedExit>> {
    Ok(child.try_wait()?.map(|status| ObservedExit {
        status,
        reaped: true,
    }))
}
