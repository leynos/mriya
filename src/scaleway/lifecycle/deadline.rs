//! Deadline arithmetic shared by the Scaleway lifecycle polling loops.
//!
//! The pure `_at` helpers take the clock reading they use, so tests can check
//! the boundary arithmetic without a real clock. The operational wrappers read
//! `tokio::time::Instant::now()` in one place, keeping direct wall-clock reads
//! out of the query and polling modules. Under a paused Tokio clock the
//! wrappers observe the paused time, so boundary tests stay deterministic.

use std::time::Duration;

use tokio::time::Instant;

/// Returns the deadline that ends `timeout` after `now`.
pub(super) fn deadline_after_at(now: Instant, timeout: Duration) -> Instant { now + timeout }

/// Returns the deadline that ends `timeout` after the current clock reading.
pub(super) fn deadline_after(timeout: Duration) -> Instant {
    deadline_after_at(Instant::now(), timeout)
}

impl crate::scaleway::ScalewayBackend {
    /// Returns the deadline for the next provider wait.
    ///
    /// The wait uses its configured timeout, but never runs past the
    /// absolute teardown deadline when cleanup installed one. Reading the
    /// clock here, at the start of each wait, keeps a late wait bounded by
    /// what remains of the teardown budget.
    pub(in crate::scaleway) fn wait_deadline(&self) -> Instant {
        let configured = deadline_after(self.wait_timeout);
        self.absolute_wait_deadline
            .map_or(configured, |limit| configured.min(limit))
    }
}

/// Reports whether `now` has reached or passed `deadline`.
pub(super) fn has_expired_at(now: Instant, deadline: Instant) -> bool { now >= deadline }

/// Reports whether the current clock reading has reached or passed `deadline`.
pub(super) fn has_expired(deadline: Instant) -> bool { has_expired_at(Instant::now(), deadline) }

/// Reports whether `now` is strictly past `deadline`.
///
/// Polling loops that permit an attempt at the deadline itself use this
/// predicate, while work that must not start once the window closes uses
/// [`has_expired_at`].
pub(super) fn has_passed_at(now: Instant, deadline: Instant) -> bool { now > deadline }

/// Reports whether the current clock reading is strictly past `deadline`.
pub(super) fn has_passed(deadline: Instant) -> bool { has_passed_at(Instant::now(), deadline) }

/// Returns how long to wait before the next poll, or `None` once `now` has
/// reached `deadline`.
///
/// The pause never extends past the polling window: once the window closes,
/// `None` tells the caller to stop instead of starting another poll.
pub(super) fn pause_before_at(
    now: Instant,
    deadline: Instant,
    interval: Duration,
) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(now);
    (!remaining.is_zero()).then_some(remaining.min(interval))
}

/// Returns how long to wait before the next poll, or `None` once the window
/// has closed.
pub(super) fn pause_before(deadline: Instant, interval: Duration) -> Option<Duration> {
    pause_before_at(Instant::now(), deadline, interval)
}

/// Returns how long to wait after an attempt observed at `now`, or `None` when
/// `now` is strictly past `deadline`.
///
/// Unlike [`pause_before_at`], a reading at the deadline itself yields a
/// zero-length pause, preserving the checks that reject only strictly past the
/// deadline.
pub(super) fn pause_until_after_at(
    now: Instant,
    deadline: Instant,
    interval: Duration,
) -> Option<Duration> {
    if has_passed_at(now, deadline) {
        None
    } else {
        Some(interval.min(deadline.saturating_duration_since(now)))
    }
}

/// Returns how long to wait after an attempt, or `None` when the deadline is
/// strictly past.
pub(super) fn pause_until_after(deadline: Instant, interval: Duration) -> Option<Duration> {
    pause_until_after_at(Instant::now(), deadline, interval)
}

#[cfg(test)]
mod tests {
    //! Boundary behaviour of the lifecycle deadline helpers.

    use super::*;

    /// The backend wait deadline never extends past an installed teardown
    /// deadline.
    #[tokio::test(start_paused = true)]
    async fn wait_deadline_honours_the_absolute_cleanup_deadline() {
        let mut backend = super::super::tests::backend_fixture();
        backend.wait_timeout = Duration::from_secs(300);
        let limit = Instant::now() + Duration::from_millis(10);
        backend.absolute_wait_deadline = Some(limit);
        assert_eq!(backend.wait_deadline(), limit);
        backend.absolute_wait_deadline = None;
        assert_eq!(
            backend.wait_deadline(),
            Instant::now() + Duration::from_secs(300)
        );
    }

    /// Every helper agrees on its boundary reading.
    #[test]
    fn boundary_predicates_and_pauses_agree() {
        let now = Instant::now();
        let deadline = deadline_after_at(now, Duration::from_secs(5));
        let interval = Duration::from_secs(2);

        assert_eq!(deadline, now + Duration::from_secs(5));
        assert!(!has_expired_at(now, deadline));
        assert!(!has_passed_at(now, deadline));
        assert_eq!(pause_before_at(now, deadline, interval), Some(interval));
        assert_eq!(
            pause_until_after_at(now, deadline, interval),
            Some(interval)
        );

        let just_before = deadline - Duration::from_millis(1);
        assert_eq!(
            pause_before_at(just_before, deadline, interval),
            Some(Duration::from_millis(1))
        );
        assert_eq!(
            pause_until_after_at(just_before, deadline, interval),
            Some(Duration::from_millis(1))
        );

        assert!(has_expired_at(deadline, deadline));
        assert!(!has_passed_at(deadline, deadline));
        assert_eq!(pause_before_at(deadline, deadline, interval), None);
        assert_eq!(
            pause_until_after_at(deadline, deadline, interval),
            Some(Duration::ZERO)
        );

        let after = deadline + Duration::from_millis(1);
        assert!(has_expired_at(after, deadline));
        assert!(has_passed_at(after, deadline));
        assert_eq!(pause_before_at(after, deadline, interval), None);
        assert_eq!(pause_until_after_at(after, deadline, interval), None);
    }

    /// The operational wrappers read the paused Tokio clock.
    #[tokio::test(start_paused = true)]
    async fn operational_helpers_follow_the_paused_clock() {
        let start = Instant::now();
        let deadline = deadline_after(Duration::from_secs(5));

        assert_eq!(deadline, start + Duration::from_secs(5));
        assert!(!has_expired(deadline));
        assert!(!has_passed(deadline));
        assert_eq!(
            pause_before(deadline, Duration::from_secs(10)),
            Some(Duration::from_secs(5))
        );
        assert_eq!(
            pause_until_after(deadline, Duration::from_secs(10)),
            Some(Duration::from_secs(5))
        );

        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(has_expired(deadline));
        assert!(!has_passed(deadline));
        assert_eq!(pause_before(deadline, Duration::from_secs(10)), None);
        assert_eq!(
            pause_until_after(deadline, Duration::from_secs(2)),
            Some(Duration::ZERO)
        );

        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(has_passed(deadline));
        assert_eq!(pause_until_after(deadline, Duration::from_secs(2)), None);
    }
}
