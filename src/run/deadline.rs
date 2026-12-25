//! Converting a request's declared expiry into a monotonic deadline.
//!
//! A request carries its expiry as an absolute Unix timestamp so a provider
//! tag and a local bound can share one value. The run enforces a monotonic
//! `Instant`, so both the CLI and the comparison derive that instant through
//! this one function and one injected clock.

use std::time::{Duration, Instant};

use thiserror::Error;

use crate::{
    backend::InstanceRequest,
    provenance::{Clock, ClockError},
};

/// Default lifetime for a command whose request declares no expiry.
///
/// Production `run` and `compare` requests always carry an expiry from
/// `apply_expiry`, so this bound only applies to a caller that supplies an
/// unbounded request. It is still a finite bound so an accidental unbounded
/// child cannot outlive the process silently.
pub const DEFAULT_COMMAND_LIFETIME: Duration = Duration::from_hours(24);

/// Why a request's expiry could not be converted into a monotonic deadline.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum RequestDeadlineError {
    /// The wall clock could not be read.
    #[error(transparent)]
    Clock(#[from] ClockError),
    /// The declared lifetime does not fit in an `Instant`.
    #[error("the declared lifetime cannot be represented as a duration")]
    Unrepresentable,
}

/// Returns the earlier of the gate and request deadlines, when either exists.
///
/// The gate carries the configured or signalled bound while the request
/// carries the operator's declared expiry. An invocation must honour both, so
/// taking the earlier bound prevents a later gate deadline from letting a
/// workload run past the request expiry (or vice versa).
pub(super) fn earliest_deadline(
    gate_deadline: Option<Instant>,
    request_deadline: Option<Instant>,
) -> Option<Instant> {
    gate_deadline.into_iter().chain(request_deadline).min()
}

/// Resolves the fallback deadline for a request that declares no expiry.
///
/// The bound is measured from the clock supplied by the caller so a failing
/// or overflowing clock is reported through the same error surface as a
/// declared expiry, rather than silently replacing the bound with a
/// wall-clock read hidden inside the helper.
///
/// # Examples
///
/// ```
/// # use mriya::provenance::SystemClock;
/// # use mriya::run::default_command_deadline;
/// let deadline = default_command_deadline(&SystemClock).expect("the clock is readable");
/// assert!(deadline > std::time::Instant::now());
/// ```
///
/// # Errors
///
/// Returns [`RequestDeadlineError::Clock`] when the clock cannot be read or
/// [`RequestDeadlineError::Unrepresentable`] when the default lifetime cannot
/// be represented as a monotonic instant.
pub fn default_command_deadline(clock: &dyn Clock) -> Result<Instant, RequestDeadlineError> {
    default_command_deadline_at(clock, clock.now_instant())
}

/// Resolves the fallback deadline as measured from `now`.
///
/// Kept separate from [`default_command_deadline`] so a test can supply the
/// base instant and assert the exact resulting deadline rather than bounding
/// it against the real monotonic clock.
fn default_command_deadline_at(
    clock: &dyn Clock,
    now: Instant,
) -> Result<Instant, RequestDeadlineError> {
    let now_unix = clock.now_unix_seconds()?;
    let expires_at = now_unix
        .checked_add(DEFAULT_COMMAND_LIFETIME.as_secs())
        .ok_or(RequestDeadlineError::Unrepresentable)?;
    let remaining = Duration::from_secs(expires_at - now_unix);
    now.checked_add(remaining)
        .ok_or(RequestDeadlineError::Unrepresentable)
}

/// Converts the request's absolute expiry into a monotonic deadline.
///
/// A request without an expiry, such as an `init` helper instance, is not
/// bounded here. A clock that cannot be read is an error rather than an absent
/// bound: silently returning `None` would remove the lifetime the operator
/// asked for, so every caller treats the error as expired.
///
/// # Examples
///
/// ```
/// # use mriya::backend::InstanceRequest;
/// # use mriya::run::request_deadline;
/// # use mriya::provenance::SystemClock;
/// let request = InstanceRequest::builder()
///     .image_label("ubuntu")
///     .instance_type("DEV1-S")
///     .zone("fr-par-1")
///     .project_id("project")
///     .architecture("x86_64")
///     .expires_at_unix_seconds(Some(4_000_000_000))
///     .build()
///     .expect("the request should build");
/// let deadline = request_deadline(&request, &SystemClock).expect("the clock is readable");
/// assert!(deadline.is_some());
/// ```
///
/// # Errors
///
/// Returns [`RequestDeadlineError`] when the clock cannot be read or the
/// declared lifetime cannot be represented as a monotonic instant.
pub fn request_deadline(
    request: &InstanceRequest,
    clock: &dyn Clock,
) -> Result<Option<Instant>, RequestDeadlineError> {
    request_deadline_at(request, clock, clock.now_instant())
}

/// Converts the request's absolute expiry into a monotonic deadline measured
/// from `now`.
///
/// Kept separate from [`request_deadline`] so a test can fix the monotonic
/// base and assert the exact resulting deadline.
fn request_deadline_at(
    request: &InstanceRequest,
    clock: &dyn Clock,
    now: Instant,
) -> Result<Option<Instant>, RequestDeadlineError> {
    let Some(expires_at) = request.expires_at_unix_seconds else {
        return Ok(None);
    };
    let now_unix = Duration::from_secs(clock.now_unix_seconds()?);
    let declared = Duration::from_secs(expires_at);
    if declared <= now_unix {
        // A declaration that is already past must read as expired, not be
        // rounded up into a fresh one-second budget.
        let past = now.checked_sub(Duration::from_secs(1)).unwrap_or(now);
        return Ok(Some(past));
    }
    let remaining = declared
        .checked_sub(now_unix)
        .ok_or(RequestDeadlineError::Unrepresentable)?;
    now.checked_add(remaining)
        .map(Some)
        .ok_or(RequestDeadlineError::Unrepresentable)
}

#[cfg(test)]
mod tests {
    //! Exact-clock tests for expiry conversion.

    use std::time::{Duration, Instant};

    use super::{
        DEFAULT_COMMAND_LIFETIME,
        RequestDeadlineError,
        default_command_deadline,
        default_command_deadline_at,
        request_deadline,
    };
    use crate::{
        backend::InstanceRequest,
        provenance::{Clock, ClockError},
    };

    /// A clock fixed at one Unix second.
    struct FixedClock(u64);

    impl Clock for FixedClock {
        fn now_rfc3339(&self) -> String { String::from("2026-01-01T00:00:00Z") }

        fn now_unix_seconds(&self) -> Result<u64, ClockError> { Ok(self.0) }
    }

    /// A clock whose second read always fails.
    struct FailingClock;

    impl Clock for FailingClock {
        fn now_rfc3339(&self) -> String { String::from("2026-01-01T00:00:00Z") }

        fn now_unix_seconds(&self) -> Result<u64, ClockError> {
            Err(ClockError::new("clock failure"))
        }
    }

    /// A valid request with the supplied expiry.
    fn request(expires_at: Option<u64>) -> InstanceRequest {
        InstanceRequest::builder()
            .image_label("ubuntu")
            .instance_type("DEV1-S")
            .zone("fr-par-1")
            .project_id("project")
            .architecture("x86_64")
            .expires_at_unix_seconds(expires_at)
            .build()
            .expect("the request should build")
    }

    #[test]
    fn an_unbounded_request_has_no_deadline_even_with_a_failing_clock() {
        let deadline = request_deadline(&request(None), &FailingClock)
            .expect("an absent expiry needs no clock read");

        assert_eq!(deadline, None);
    }

    #[test]
    fn a_future_expiry_yields_a_future_deadline() {
        let now = Instant::now();
        let deadline = request_deadline(&request(Some(1_100)), &FixedClock(1_000))
            .expect("the fixed clock is readable")
            .expect("a deadline");

        assert!(deadline >= now + Duration::from_secs(90), "{deadline:?}");
    }

    #[test]
    fn an_already_expired_request_yields_a_past_deadline() {
        let deadline = request_deadline(&request(Some(1_000)), &FixedClock(1_000))
            .expect("the fixed clock is readable")
            .expect("a deadline");

        assert!(
            deadline <= Instant::now(),
            "an expiry equal to the current second is already past"
        );
    }

    #[test]
    fn a_clock_failure_is_reported_rather_than_treated_as_unbounded() {
        let err = request_deadline(&request(Some(1_000)), &FailingClock)
            .expect_err("a failing clock must fail closed");

        assert!(matches!(err, RequestDeadlineError::Clock(_)), "{err:?}");
    }

    #[test]
    fn an_unrepresentable_lifetime_is_reported() {
        let err = request_deadline(&request(Some(u64::MAX)), &FixedClock(0))
            .expect_err("a lifetime beyond Instant must not become unbounded");

        assert!(
            matches!(err, RequestDeadlineError::Unrepresentable),
            "{err:?}"
        );
    }

    #[test]
    fn a_default_deadline_is_exactly_the_lifetime_after_the_base_instant() {
        let base = Instant::now();
        let deadline =
            default_command_deadline_at(&FixedClock(1_000), base).expect("the fixed clock");

        assert_eq!(
            deadline,
            base + DEFAULT_COMMAND_LIFETIME,
            "the fallback must be exactly the default lifetime after the base instant"
        );
    }

    #[test]
    fn a_failing_clock_rejects_the_default_deadline() {
        let err = default_command_deadline(&FailingClock)
            .expect_err("a failing clock must not yield a silent fallback");

        assert!(matches!(err, RequestDeadlineError::Clock(_)), "{err:?}");
    }

    #[test]
    fn a_clock_near_the_end_of_unix_time_cannot_set_a_default_deadline() {
        let err = default_command_deadline_at(&FixedClock(u64::MAX), Instant::now())
            .expect_err("overflowing the Unix second count must be reported");

        assert!(
            matches!(err, RequestDeadlineError::Unrepresentable),
            "{err:?}"
        );
    }
}
