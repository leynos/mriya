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
    sync::{
        Arc,
        Mutex,
        mpsc::{self, Receiver, RecvTimeoutError},
    },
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
    let (receiver, completion) = spawn_waiter(child);
    loop {
        if Instant::now() >= deadline {
            return drain_or_expire(&receiver, &completion, &target);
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

/// The instant the waiter observed the child's completion.
type CompletionSlot = Arc<Mutex<Option<Instant>>>;

/// Spawns the thread that reaps `child` and reports when it finished.
///
/// The completion instant is published in shared state before the channel
/// send, so the polling thread can tell a timely completion from a late one
/// even when delivery itself is delayed.
fn spawn_waiter(mut child: Child) -> (Receiver<(io::Result<ExitStatus>, Instant)>, CompletionSlot) {
    let (sender, receiver) = mpsc::channel();
    let completion = Arc::new(Mutex::new(None));
    let published = Arc::clone(&completion);
    thread::spawn(move || {
        let outcome = child.wait();
        let completed_at = Instant::now();
        if let Ok(mut slot) = published.lock() {
            *slot = Some(completed_at);
        }
        // The caller stops listening after a deadline, so a closed channel is
        // expected rather than an error.
        drop(sender.send((outcome, completed_at)));
    });
    (receiver, completion)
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

/// Drains a result completed before the deadline, or reports the expiry.
///
/// The polling thread may be descheduled while the waiter records a
/// completion that happened before the deadline. When the shared state says
/// the child completed in time, the result is awaited even if the channel
/// delivery itself is late; an unexplained silence still expires.
fn drain_or_expire(
    receiver: &Receiver<(io::Result<ExitStatus>, Instant)>,
    completion: &CompletionSlot,
    target: &WaitTarget<'_>,
) -> Result<ExitStatus, SyncError> {
    let completed_in_time = completion
        .lock()
        .ok()
        .and_then(|slot| *slot)
        .is_some_and(|at| at < target.deadline);
    if completed_in_time {
        return match receiver.recv() {
            Ok((Ok(status), _)) => Ok(status),
            Ok((Err(err), _)) => Err(spawn_error(target.program, &err)),
            Err(_) => expired(target),
        };
    }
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
        stop_note: String::new(),
    })
}

/// Builds the error a failed spawn or wait reports.
fn spawn_error(program: &str, err: &io::Error) -> SyncError {
    SyncError::Spawn {
        program: program.to_owned(),
        message: err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    //! Completion delivery independent of the polling thread's schedule.

    use std::{
        sync::{Arc, Mutex},
        thread,
        time::{Duration, Instant},
    };

    use super::{WaitTarget, drain_or_expire};
    use crate::sync::SyncError;

    /// A completion recorded in time is returned even when delivery is late.
    #[test]
    fn a_timely_completion_is_returned_when_delivery_is_delayed() {
        let (sender, receiver) = std::sync::mpsc::channel();
        let completion = Arc::new(Mutex::new(Some(Instant::now())));
        let target = WaitTarget {
            pid: u32::MAX,
            group: None,
            deadline: Instant::now() + Duration::from_secs(30),
            program: "test",
        };
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            let status = std::process::Command::new("true")
                .status()
                .expect("true should run");
            drop(sender.send((Ok(status), Instant::now())));
        });

        let result = drain_or_expire(&receiver, &completion, &target);

        assert!(result.is_ok(), "{result:?}");
    }

    /// A completion recorded after the deadline still expires.
    #[test]
    fn a_late_completion_expires() {
        let (_sender, receiver) = std::sync::mpsc::channel();
        let completion = Arc::new(Mutex::new(Some(Instant::now())));
        let target = WaitTarget {
            pid: u32::MAX,
            group: None,
            deadline: Instant::now()
                .checked_sub(Duration::from_secs(1))
                .expect("a past instant"),
            program: "test",
        };

        let result = drain_or_expire(&receiver, &completion, &target);

        assert!(matches!(result, Err(SyncError::DeadlineExceeded { .. })));
    }
}
