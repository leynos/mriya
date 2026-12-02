//! The lifecycle gate: declared lifetime and cancellation signals.
//!
//! A run has two independent reasons to stop early. Its declared lifetime can
//! expire, or the operator can send an interrupt. Both are checked between
//! lifecycle steps rather than from inside a blocking provider call, so the
//! instance is always torn down by the normal path. Individual remote commands
//! are additionally bounded in the guest by `timeout`, which the syncer
//! applies from the same deadline.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use super::RunError;
use crate::provenance::RunStatus;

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
#[derive(Clone, Debug, Default)]
pub struct RunGate {
    /// Absolute time by which the run must finish.
    deadline: Option<Instant>,
    /// Termination signal state, when listeners were installed.
    cancellation: Option<Cancellation>,
}

impl RunGate {
    /// Creates a gate from an optional deadline and cancellation flag.
    #[must_use]
    pub const fn new(deadline: Option<Instant>, cancellation: Option<Cancellation>) -> Self {
        Self {
            deadline,
            cancellation,
        }
    }

    /// Returns the gate's deadline, when one was declared.
    #[must_use]
    pub const fn deadline(&self) -> Option<Instant> { self.deadline }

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
    pub fn stop(&self) -> Option<RunStop> {
        let expired = self.deadline.is_some_and(|limit| Instant::now() >= limit);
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

    use super::{Cancellation, RunGate, RunStop};
    use crate::provenance::RunStatus;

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
    fn a_passed_deadline_stops_as_expired() {
        let past = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .expect("a past instant");

        assert_eq!(
            RunGate::new(Some(past), None).stop(),
            Some(RunStop::Expired)
        );
    }

    #[test]
    fn a_future_deadline_does_not_stop() {
        let future = Instant::now()
            .checked_add(Duration::from_secs(60))
            .expect("a future instant");

        assert!(RunGate::new(Some(future), None).stop().is_none());
    }

    #[test]
    fn cancellation_takes_precedence_over_expiry() {
        let past = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .expect("a past instant");
        let cancellation = Cancellation::new();
        cancellation.cancel();

        let gate = RunGate::new(Some(past), Some(cancellation));

        assert_eq!(gate.stop(), Some(RunStop::Interrupted));
    }
}
