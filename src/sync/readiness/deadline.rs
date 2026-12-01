//! Pure deadline arithmetic for the authenticated readiness gate.
//!
//! The helpers take the clock reading they use, so property tests can check
//! the deadline invariants without waiting on a real or paused clock.

use std::time::Duration;

use tokio::time::Instant;

/// Returns the deadline for the next attempt, or `None` once it is spent.
///
/// The remaining budget becomes the attempt's own deadline, so a runner that
/// honours per-call deadlines stops a probe at the gate's deadline. No attempt
/// starts after the deadline. A runner that ignores the deadline can outlive
/// it; the gate then rejects that result, but it cannot interrupt the call.
pub(super) fn next_attempt_deadline(deadline: Instant) -> Option<std::time::Instant> {
    next_attempt_deadline_at(Instant::now(), deadline)
}

/// Returns the attempt bound for a probe observed at `now`.
///
/// Split from [`next_attempt_deadline`] so a property test can supply the
/// reading and check the deadline invariant without waiting on a clock.
pub(crate) fn next_attempt_deadline_at(
    now: Instant,
    deadline: Instant,
) -> Option<std::time::Instant> {
    let remaining = deadline.checked_duration_since(now)?;
    if remaining.is_zero() {
        return None;
    }
    // Return the stored deadline rather than rebuilding it from a second clock
    // reading: the two readings could differ, letting the probe bound fall
    // later than the gate deadline it is supposed to equal.
    Some(deadline.into_std())
}

/// Returns how long to wait before the next attempt, or `None` at the deadline.
///
/// Waiting the smaller of the interval and the remaining budget keeps the gate
/// from sleeping past its own deadline when the two disagree.
pub(super) fn attempt_pause(deadline: Instant, interval: Duration) -> Option<Duration> {
    attempt_pause_at(Instant::now(), deadline, interval)
}

/// Returns the pause after a probe observed at `now`.
///
/// Split from [`attempt_pause`] so a property test can supply the clock
/// reading and check that the pause never exceeds the interval or the
/// remaining budget.
pub(crate) fn attempt_pause_at(
    now: Instant,
    deadline: Instant,
    interval: Duration,
) -> Option<Duration> {
    let remaining = deadline.checked_duration_since(now)?;
    (!remaining.is_zero()).then(|| interval.min(remaining))
}
