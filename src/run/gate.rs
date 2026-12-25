//! The lifecycle gate: declared lifetime and cancellation signals.
//!
//! A run has two independent reasons to stop early. Its declared lifetime can
//! expire, or the operator can send an interrupt. Both are checked between
//! lifecycle steps rather than from inside a blocking provider call, so the
//! instance is always torn down by the normal path. Individual remote commands
//! are additionally bounded in the guest by `timeout`, which the syncer
//! applies from the same deadline.

use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use super::RunError;
use crate::provenance::RunStatus;

/// Supplies the monotonic instant a [`RunGate`] compares its deadline against.
///
/// The deadline is a monotonic `Instant`, so the gate reads a monotonic source
/// rather than the wall clock. Keeping that read behind a trait lets a test fix
/// the instant and prove the deadline boundary without sleeping or reading real
/// time.
pub trait MonotonicClock: fmt::Debug + Send + Sync {
    /// Returns the current monotonic instant.
    fn now(&self) -> Instant;
}

/// The real monotonic clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemMonotonicClock;

impl MonotonicClock for SystemMonotonicClock {
    fn now(&self) -> Instant { Instant::now() }
}

/// The process-wide monotonic clock, usable where a `'static` source is needed.
pub static SYSTEM_MONOTONIC_CLOCK: SystemMonotonicClock = SystemMonotonicClock;

/// A cancellation flag shared by the signal listeners and the orchestrator.
#[derive(Clone, Debug, Default)]
pub struct Cancellation {
    /// Set once a termination signal arrives.
    cancelled: Arc<AtomicBool>,
}

impl Cancellation {
    /// Creates an unset flag.
    #[must_use]
    pub fn new() -> Self { Self::default() }

    /// Marks the run as cancelled.
    pub fn cancel(&self) { self.cancelled.store(true, Ordering::SeqCst); }

    /// Returns whether cancellation was requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool { self.cancelled.load(Ordering::SeqCst) }
}

/// Why a run stopped before finishing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunStop {
    /// A termination signal was received.
    Interrupted,
    /// The declared lifetime expired.
    Expired,
}

impl RunStop {
    /// Returns the manifest status this stop records.
    #[must_use]
    pub const fn status(self) -> RunStatus {
        match self {
            Self::Interrupted => RunStatus::Interrupted,
            Self::Expired => RunStatus::Expired,
        }
    }

    /// Builds a human-readable message naming the step that was stopped.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::run::RunStop;
    ///
    /// assert!(RunStop::Expired.message("before sync").contains("expired"));
    /// ```
    #[must_use]
    pub fn message(self, step: &str) -> String {
        match self {
            Self::Interrupted => format!("interrupted by a termination signal {step}"),
            Self::Expired => format!("the declared lifetime expired {step}"),
        }
    }

    /// Converts the stop into the matching run error.
    #[must_use]
    pub const fn into_error<E: std::error::Error + 'static>(self, message: String) -> RunError<E> {
        match self {
            Self::Interrupted => RunError::Interrupted { message },
            Self::Expired => RunError::Expired { message },
        }
    }
}

/// The deadline and cancellation state shared by one run.
#[derive(Clone, Debug)]
pub struct RunGate {
    /// Absolute time by which the run must finish.
    deadline: Option<Instant>,
    /// Termination signal state, when listeners were installed.
    cancellation: Option<Cancellation>,
    /// Monotonic source the deadline is compared against.
    clock: Arc<dyn MonotonicClock>,
}

impl Default for RunGate {
    fn default() -> Self {
        Self {
            deadline: None,
            cancellation: None,
            clock: Arc::new(SystemMonotonicClock),
        }
    }
}

/// A borrowed monotonic source adapted to the gate's shared handle.
#[derive(Debug)]
struct BorrowedMonotonicClock(&'static dyn MonotonicClock);

impl MonotonicClock for BorrowedMonotonicClock {
    fn now(&self) -> Instant { self.0.now() }
}

impl RunGate {
    /// Creates a gate from an optional deadline and cancellation flag.
    #[must_use]
    pub fn new(deadline: Option<Instant>, cancellation: Option<Cancellation>) -> Self {
        Self {
            deadline,
            cancellation,
            clock: Arc::new(SystemMonotonicClock),
        }
    }

    /// Replaces the monotonic source the deadline is compared against.
    ///
    /// Production uses [`SYSTEM_MONOTONIC_CLOCK`]; a test supplies a fixed
    /// source so the deadline boundary is deterministic.
    #[must_use]
    pub fn with_monotonic_clock(mut self, clock: &'static dyn MonotonicClock) -> Self {
        self.clock = Arc::new(BorrowedMonotonicClock(clock));
        self
    }

    /// Replaces the monotonic source with a shared handle.
    ///
    /// The CLI composition root builds one source and hands the same handle to
    /// the gate and the command workflow, so both read one monotonic clock.
    #[must_use]
    pub fn with_shared_monotonic_clock(mut self, clock: Arc<dyn MonotonicClock>) -> Self {
        self.clock = clock;
        self
    }

    /// Returns the gate's deadline, when one was declared.
    #[must_use]
    pub const fn deadline(&self) -> Option<Instant> { self.deadline }

    /// Returns the current instant from the gate's monotonic source.
    #[must_use]
    pub fn now(&self) -> Instant { self.clock.now() }

    /// Returns whether cancellation was requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancellation
            .as_ref()
            .is_some_and(Cancellation::is_cancelled)
    }

    /// Returns why the run should stop now, if it should.
    ///
    /// Cancellation takes precedence over expiry so an operator's interrupt is
    /// reported as an interrupt rather than as an expiry that happened to be
    /// close. The deadline is observed first and the flag second: a signal
    /// that arrives during the check is then still reported as an interrupt.
    #[must_use]
    pub fn stop(&self) -> Option<RunStop> { self.stop_at(self.now()) }

    /// Returns why the run should stop at the supplied monotonic instant.
    ///
    /// The caller supplies `now` when it has already read the gate's clock, so
    /// several deadlines can be checked against one instant rather than each
    /// read racing the deadline.
    #[must_use]
    pub fn stop_at(&self, now: Instant) -> Option<RunStop> {
        let expired = self.deadline.is_some_and(|limit| now >= limit);
        if self.is_cancelled() {
            return Some(RunStop::Interrupted);
        }
        if expired {
            return Some(RunStop::Expired);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    //! Gate and stop classification.

    use std::time::{Duration, Instant};

    use super::{Cancellation, MonotonicClock, RunGate, RunStop};
    use crate::provenance::RunStatus;

    /// A monotonic source fixed at one instant.
    #[derive(Debug)]
    struct FixedMonotonicClock(Instant);

    impl MonotonicClock for FixedMonotonicClock {
        fn now(&self) -> Instant { self.0 }
    }

    /// Builds a gate whose clock reports `now`, leaking the fixed clock so the
    /// gate's `'static` source outlives the test.
    fn gate_at(
        now: Instant,
        deadline: Option<Instant>,
        cancellation: Option<Cancellation>,
    ) -> RunGate {
        let clock: &'static FixedMonotonicClock = Box::leak(Box::new(FixedMonotonicClock(now)));
        RunGate::new(deadline, cancellation).with_monotonic_clock(clock)
    }

    #[test]
    fn a_cancellation_flag_is_shared_between_clones() {
        let cancellation = Cancellation::new();
        let clone = cancellation.clone();
        assert!(!cancellation.is_cancelled());

        clone.cancel();

        assert!(cancellation.is_cancelled());
    }

    #[test]
    fn a_stop_reports_its_status_and_message() {
        for (stop, status, fragment) in [
            (RunStop::Interrupted, RunStatus::Interrupted, "interrupted"),
            (RunStop::Expired, RunStatus::Expired, "expired"),
        ] {
            assert_eq!(stop.status(), status);
            assert!(stop.message("before sync").contains(fragment));
        }
    }

    #[test]
    fn a_stop_becomes_the_matching_error() {
        let interrupted: crate::run::RunError<crate::backend::BackendError> =
            RunStop::Interrupted.into_error(String::from("stopped"));
        assert!(matches!(
            interrupted,
            crate::run::RunError::Interrupted { .. }
        ));

        let expired: crate::run::RunError<crate::backend::BackendError> =
            RunStop::Expired.into_error(String::from("stopped"));
        assert!(matches!(expired, crate::run::RunError::Expired { .. }));
    }

    #[test]
    fn a_gate_with_no_deadline_has_no_deadline() {
        let gate = RunGate::new(None, None);

        assert!(gate.deadline().is_none());
        assert!(!gate.is_cancelled());
        assert!(gate.stop().is_none());
    }

    #[test]
    fn a_deadline_equal_to_the_fixed_instant_stops_as_expired() {
        let now = Instant::now();
        let gate = gate_at(now, Some(now), None);

        assert_eq!(gate.stop(), Some(RunStop::Expired));
        assert_eq!(gate.stop_at(now), Some(RunStop::Expired));
    }

    #[test]
    fn a_future_deadline_does_not_stop_at_the_fixed_instant() {
        let now = Instant::now();
        let future = now + Duration::from_secs(60);
        let gate = gate_at(now, Some(future), None);

        assert!(gate.stop().is_none());
    }

    #[test]
    fn cancellation_takes_precedence_over_expiry_at_the_fixed_instant() {
        let now = Instant::now();
        let past = now
            .checked_sub(Duration::from_secs(1))
            .expect("a past instant");
        let cancellation = Cancellation::new();
        cancellation.cancel();
        let gate = gate_at(now, Some(past), Some(cancellation));

        assert_eq!(gate.stop(), Some(RunStop::Interrupted));
    }
}
