//! Shared state and exit-observation types for the bounded waiter.
//!
//! The waiter thread publishes the leader's exit instant independently of the
//! channel notice it sends, so the caller can accept a timely exit whose
//! notice arrives late. Keeping those types apart from the bounded wait keeps
//! each file small and lets tests drive the slot and channel directly.

use std::{
    io,
    process::ExitStatus,
    sync::{
        Arc,
        Mutex,
        mpsc::{Receiver, RecvTimeoutError},
    },
    time::Instant,
};

use super::streaming::DEADLINE_POLL_INTERVAL;

/// The caller's request for the waiter to stop or reap the child.
#[derive(Debug, Default)]
pub(super) struct StopRequest {
    /// Set once the caller asks for the action.
    requested: std::sync::atomic::AtomicBool,
}

impl StopRequest {
    /// Asks the waiter to act at its next observation.
    pub(super) fn request(&self) {
        self.requested
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Reports whether the action has been requested.
    pub(super) fn is_requested(&self) -> bool {
        self.requested.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// The instant the waiter observed the leader's exit.
pub(super) type CompletionSlot = Arc<Mutex<Option<Instant>>>;

/// An early notice the waiter sends when the leader exits or waiting fails.
#[derive(Debug)]
pub(super) enum ExitSignal {
    /// The leader was observed to exit at this instant, unreaped on Unix.
    Exited(Instant),
    /// Waiting failed before a status was available.
    Failed(io::Error),
}

/// What the waiter thread reports once the child has been reaped.
pub(super) struct WaiterReport {
    /// The exit status, or why waiting failed.
    pub(super) outcome: io::Result<ExitStatus>,
    /// The cleanup note a requested stop produced, when there was one.
    pub(super) stop_note: Option<String>,
}

impl WaiterReport {
    /// Builds a report for a child the waiter has reaped.
    pub(super) const fn new(outcome: io::Result<ExitStatus>, stop_note: Option<String>) -> Self {
        Self { outcome, stop_note }
    }
}

/// How waiting for the leader's exit ended before the deadline.
#[derive(Debug)]
pub(super) enum ExitWait {
    /// The leader was observed to exit at this instant.
    Exited(Instant),
    /// The deadline passed before the leader was seen to exit.
    DeadlineReached,
    /// Waiting for the child failed.
    Failed(io::Error),
}

/// Waits for the leader's exit notice, bounded by `limit`.
///
/// The shared completion slot is checked first, so a timely exit is accepted
/// even when its channel delivery arrives after the deadline. The slot and the
/// channel are independent: the waiter publishes the slot before sending the
/// notice, and the caller may read either first.
pub(super) fn wait_for_exit(
    receiver: &Receiver<ExitSignal>,
    completion: &CompletionSlot,
    limit: Instant,
) -> ExitWait {
    loop {
        if let Some(at) = recorded_exit(completion) {
            return classify_exit(at, limit);
        }
        let now = Instant::now();
        if now >= limit {
            return recorded_exit(completion)
                .map_or(ExitWait::DeadlineReached, |at| classify_exit(at, limit));
        }
        let wait = (limit - now).min(DEADLINE_POLL_INTERVAL);
        match receiver.recv_timeout(wait) {
            Ok(ExitSignal::Exited(at)) => return classify_exit(at, limit),
            Ok(ExitSignal::Failed(err)) => return ExitWait::Failed(err),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return ExitWait::Failed(waiter_ended()),
        }
    }
}

/// Classifies an exit instant against the deadline.
fn classify_exit(at: Instant, limit: Instant) -> ExitWait {
    if at < limit {
        ExitWait::Exited(at)
    } else {
        ExitWait::DeadlineReached
    }
}

/// Builds the error for a waiter that ended without a status.
fn waiter_ended() -> io::Error { io::Error::other("the command waiter ended without a status") }

/// Reads the exit instant the waiter published, if any.
fn recorded_exit(completion: &CompletionSlot) -> Option<Instant> {
    completion.lock().ok().and_then(|slot| *slot)
}
