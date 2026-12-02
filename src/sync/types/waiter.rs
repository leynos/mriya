//! Bounded waiting for one child process.
//!
//! The child is reaped by a waiter thread, so its completion time is recorded
//! independently of the polling thread. A status observed after the deadline
//! is accepted only when the child actually finished before it, and the caller
//! returns on expiry without blocking on a process stuck in uninterruptible
//! I/O.

use std::{
    io,
    process::{Child, ExitStatus},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::Instant,
};

use super::{deadline::kill_tree, streaming::DEADLINE_POLL_INTERVAL};
use crate::sync::SyncError;

/// The child and bound one waiter poll applies to.
#[derive(Clone, Copy)]
struct WaitTarget<'a> {
    /// Process identifier of the child the waiter owns.
    pid: u32,
    /// Process group to stop on expiry, when one was created.
    group: Option<u32>,
    /// Absolute time by which the child must finish.
    deadline: Instant,
    /// Command name used in errors.
    program: &'a str,
}

/// Waits for `child`, killing it once `deadline` passes.
///
/// The child is handed to a waiter thread, so its completion time is recorded
/// independently of this polling thread. On expiry the caller returns
/// immediately while the waiter reaps the child.
pub(super) fn wait_bounded(
    child: Child,
    deadline: Instant,
    program: &str,
    group: Option<u32>,
) -> Result<ExitStatus, SyncError> {
    let target = WaitTarget {
        pid: child.id(),
        group,
        deadline,
        program,
    };
    let receiver = spawn_waiter(child);
    loop {
        if Instant::now() >= deadline {
            return drain_or_expire(&receiver, &target);
        }
        match next_waiter_event(&receiver, &target) {
            Some(WaiterEvent::Finished(status)) => return Ok(status),
            Some(WaiterEvent::FinishedLate) => return expired(&target),
            Some(WaiterEvent::Lost(error)) => return Err(error),
            None => {}
        }
    }
}

/// One observation from the waiter thread, or a poll tick with none.
enum WaiterEvent {
    /// The child finished before the deadline.
    Finished(ExitStatus),
    /// The child finished, but only after the deadline.
    FinishedLate,
    /// Waiting failed before a status was available.
    Lost(SyncError),
}

/// Spawns the thread that reaps `child` and reports when it finished.
fn spawn_waiter(mut child: Child) -> Receiver<(io::Result<ExitStatus>, Instant)> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let outcome = child.wait();
        let completed_at = Instant::now();
        // The caller stops listening after a deadline, so a closed channel is
        // expected rather than an error.
        drop(sender.send((outcome, completed_at)));
    });
    receiver
}

/// Waits one poll interval for the waiter, classifying what it reported.
fn next_waiter_event(
    receiver: &Receiver<(io::Result<ExitStatus>, Instant)>,
    target: &WaitTarget<'_>,
) -> Option<WaiterEvent> {
    let wait = target
        .deadline
        .saturating_duration_since(Instant::now())
        .min(DEADLINE_POLL_INTERVAL);
    match receiver.recv_timeout(wait) {
        Ok((Ok(status), completed_at)) if completed_at < target.deadline => {
            Some(WaiterEvent::Finished(status))
        }
        Ok((Ok(_), _)) => Some(WaiterEvent::FinishedLate),
        Ok((Err(err), _)) => Some(WaiterEvent::Lost(spawn_error(target.program, &err))),
        Err(RecvTimeoutError::Timeout) => None,
        Err(RecvTimeoutError::Disconnected) => Some(WaiterEvent::Lost(spawn_error(
            target.program,
            &io::Error::other("the command waiter ended without a status"),
        ))),
    }
}

/// Drains a result queued just before the deadline, or reports the expiry.
///
/// The polling thread may be descheduled while the waiter records a
/// completion that happened before the deadline. A short extra receive keeps
/// that result from being discarded.
fn drain_or_expire(
    receiver: &Receiver<(io::Result<ExitStatus>, Instant)>,
    target: &WaitTarget<'_>,
) -> Result<ExitStatus, SyncError> {
    match receiver.recv_timeout(DEADLINE_POLL_INTERVAL) {
        Ok((Ok(status), completed_at)) if completed_at < target.deadline => Ok(status),
        _ => expired(target),
    }
}

/// Stops the bounded child and reports the expiry.
fn expired(target: &WaitTarget<'_>) -> Result<ExitStatus, SyncError> {
    kill_tree(target.pid, target.group);
    Err(SyncError::DeadlineExceeded {
        program: target.program.to_owned(),
    })
}

/// Builds the error a failed spawn or wait reports.
fn spawn_error(program: &str, err: &io::Error) -> SyncError {
    SyncError::Spawn {
        program: program.to_owned(),
        message: err.to_string(),
    }
}
