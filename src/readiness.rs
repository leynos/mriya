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

/// How long a workflow will wait for the configured account to authenticate.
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
