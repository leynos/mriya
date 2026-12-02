//! The adapter's timing policy for authenticated readiness probes.

use std::time::Duration;

/// Default delay between authenticated readiness probes.
pub const DEFAULT_SSH_READINESS_INTERVAL: Duration = Duration::from_secs(5);

/// Default total time allowed for authenticated readiness.
///
/// Shares the domain budget so the workflow default and the adapter's policy
/// default cannot drift.
pub const DEFAULT_SSH_READINESS_TIMEOUT: Duration = crate::readiness::DEFAULT_READINESS_BUDGET;

/// Timing for the authenticated readiness gate.
///
/// The defaults use the same 300-second budget and five-second interval as the
/// Scaleway backend's TCP readiness settings, but the gate receives that budget
/// in addition to the TCP pre-gate. A TCP probe that finishes early simply
/// leaves the whole 300 seconds to authentication, so the combined readiness
/// phase can last longer than either wait alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SshReadinessPolicy {
    /// Delay between probes.
    interval: Duration,
    /// Total time allowed before the gate gives up.
    timeout: Duration,
}

impl SshReadinessPolicy {
    /// Creates a policy that probes every `interval` for at most `timeout`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use mriya::sync::SshReadinessPolicy;
    ///
    /// let policy = SshReadinessPolicy::new(Duration::from_secs(1), Duration::from_secs(30));
    /// assert_eq!(policy.interval(), Duration::from_secs(1));
    /// assert_eq!(policy.timeout(), Duration::from_secs(30));
    /// ```
    #[must_use]
    pub const fn new(interval: Duration, timeout: Duration) -> Self { Self { interval, timeout } }

    /// Returns the delay between probes.
    #[must_use]
    pub const fn interval(&self) -> Duration { self.interval }

    /// Returns the total time allowed for authentication.
    #[must_use]
    pub const fn timeout(&self) -> Duration { self.timeout }
}

impl Default for SshReadinessPolicy {
    fn default() -> Self {
        Self::new(
            DEFAULT_SSH_READINESS_INTERVAL,
            DEFAULT_SSH_READINESS_TIMEOUT,
        )
    }
}

#[cfg(test)]
mod tests {
    //! Pins the adapter defaults a workflow budget is translated against.

    use super::*;

    /// The default policy keeps the documented interval and budget.
    #[test]
    fn the_default_policy_pins_the_interval_and_budget() {
        let policy = SshReadinessPolicy::default();

        assert_eq!(policy.interval(), Duration::from_secs(5));
        assert_eq!(policy.timeout(), Duration::from_secs(300));
        assert_eq!(policy.interval(), DEFAULT_SSH_READINESS_INTERVAL);
        assert_eq!(policy.timeout(), DEFAULT_SSH_READINESS_TIMEOUT);
        assert_eq!(
            DEFAULT_SSH_READINESS_TIMEOUT,
            crate::readiness::DEFAULT_READINESS_BUDGET
        );
    }
}
