//! Authentication-readiness vocabulary shared by the run and init workflows.
//!
//! The orchestrators choose how long to wait for the configured account to
//! authenticate, in domain terms. The sync adapter translates that budget into
//! its SSH probe policy, keeps the retry interval and probe mechanics, and
//! reports a failure back as [`AccessReadinessFailure`]. Nothing here knows about
//! SSH, identities or exit statuses.

use std::{fmt, time::Duration};

/// Default total time allowed for authenticated readiness (five minutes).
pub const DEFAULT_READINESS_BUDGET: Duration = Duration::from_secs(300);

/// How long the whole bootstrap may take: the TCP wait plus authentication.
///
/// A workflow starts the budget before the TCP pre-gate and passes the
/// remaining time to the authentication gate, so the two steps cannot each
/// spend the full budget in turn.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AccessReadiness {
    /// Total time the readiness gate may spend.
    budget: Duration,
}

impl AccessReadiness {
    /// Creates a readiness budget.
    #[must_use]
    pub const fn new(budget: Duration) -> Self { Self { budget } }

    /// Returns the total budget.
    #[must_use]
    pub const fn budget(self) -> Duration { self.budget }

    /// Returns the budget left after `elapsed`, never below zero.
    #[must_use]
    pub const fn remaining_after(self, elapsed: Duration) -> Self {
        Self::new(self.budget.saturating_sub(elapsed))
    }

    /// Returns this budget capped at `remaining`.
    ///
    /// A run whose declared lifetime is shorter than the readiness budget must
    /// still reach cleanup when that lifetime expires, so the wait is capped at
    /// the time left before the run gate's deadline.
    #[must_use]
    pub const fn capped_to(self, remaining: Duration) -> Self {
        let is_shorter = remaining.as_secs() < self.budget.as_secs()
            || (remaining.as_secs() == self.budget.as_secs()
                && remaining.subsec_nanos() < self.budget.subsec_nanos());
        if is_shorter {
            Self::new(remaining)
        } else {
            self
        }
    }
}

impl Default for AccessReadiness {
    fn default() -> Self { Self::new(DEFAULT_READINESS_BUDGET) }
}

/// Why authentication readiness was not established, in domain terms.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccessReadinessFailure {
    /// Completed probes before the gate gave up.
    attempts: u32,
    /// Time the gate spent inside its budget.
    elapsed: Duration,
    /// Human-readable reason, including the adapter's last diagnostic.
    reason: String,
}

impl AccessReadinessFailure {
    /// Builds a readiness failure report.
    pub fn new(attempts: u32, elapsed: Duration, reason: impl Into<String>) -> Self {
        Self {
            attempts,
            elapsed,
            reason: reason.into(),
        }
    }

    /// Returns the number of completed probes.
    #[must_use]
    pub const fn attempts(&self) -> u32 { self.attempts }

    /// Returns the time the gate spent.
    #[must_use]
    pub const fn elapsed(&self) -> Duration { self.elapsed }

    /// Returns the human-readable reason.
    #[must_use]
    pub fn reason(&self) -> &str { &self.reason }
}

impl fmt::Display for AccessReadinessFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.reason)
    }
}

impl std::error::Error for AccessReadinessFailure {}

#[cfg(test)]
mod tests {
    //! The shared bootstrap budget's arithmetic.

    use super::*;

    /// The default budget is 300 seconds.
    #[test]
    fn the_default_budget_is_300_seconds() {
        assert_eq!(
            AccessReadiness::default().budget(),
            Duration::from_secs(300)
        );
        assert_eq!(
            AccessReadiness::default().budget(),
            DEFAULT_READINESS_BUDGET
        );
    }

    /// Time spent on TCP readiness is deducted from the authentication budget.
    #[test]
    fn elapsed_time_reduces_the_remaining_budget() {
        let readiness = AccessReadiness::new(Duration::from_secs(300));

        assert_eq!(
            readiness.remaining_after(Duration::from_secs(200)).budget(),
            Duration::from_secs(100)
        );
        assert_eq!(
            readiness.remaining_after(Duration::from_secs(400)).budget(),
            Duration::ZERO
        );
    }

    /// A shorter remaining run lifetime caps the readiness wait.
    #[test]
    fn a_shorter_run_lifetime_caps_the_readiness_budget() {
        let readiness = AccessReadiness::new(Duration::from_secs(300));

        assert_eq!(
            readiness.capped_to(Duration::from_secs(60)).budget(),
            Duration::from_secs(60)
        );
        assert_eq!(
            readiness.capped_to(Duration::from_secs(600)).budget(),
            Duration::from_secs(300),
            "a longer remaining lifetime leaves the readiness budget intact"
        );
    }
}
