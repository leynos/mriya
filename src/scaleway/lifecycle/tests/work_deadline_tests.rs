//! Request timeouts derived from the shared run budget.
//!
//! The work budget bounds in-flight provider requests by the remaining time,
//! while cleanup disables it and keeps the shared per-request timeout. These
//! tests pin those boundaries and the stopped-run behaviour a request can
//! observe.

use std::time::{Duration, Instant};

use rstest::rstest;

use crate::{
    ScalewayBackend,
    run_control::{RunControl, StopReason},
    scaleway::lifecycle::HTTP_TIMEOUT,
};

/// Builds a backend with an active deadline bound to a fresh control.
fn controlled_backend(control: &RunControl) -> ScalewayBackend {
    super::backend_fixture().with_run_control(control.clone())
}

/// A live backend clamps a provider request to the remaining run budget.
#[tokio::test(start_paused = true)]
async fn a_short_remaining_budget_clamps_the_request_timeout() {
    let control = RunControl::with_deadline(Instant::now() + Duration::from_secs(5));
    let backend = controlled_backend(&control);

    let timeout = backend.request_timeout();

    assert!(
        timeout <= Duration::from_secs(5) && timeout > Duration::ZERO,
        "the timeout must stay inside the remaining budget: {timeout:?}"
    );
}

/// An exhausted deadline still yields a positive, minimal request timeout.
#[tokio::test(start_paused = true)]
async fn an_exhausted_budget_keeps_a_positive_request_timeout() {
    let past = Instant::now()
        .checked_sub(Duration::from_millis(1))
        .expect("the instant stays representable");
    let control = RunControl::with_deadline(past);
    let backend = controlled_backend(&control);

    let timeout = backend.request_timeout();

    assert_eq!(timeout, Duration::from_millis(1));
}

/// A backend without a configured deadline uses the shared request timeout.
#[test]
fn an_unbounded_backend_uses_the_shared_request_timeout() {
    let control = RunControl::new();
    let backend = controlled_backend(&control);

    assert_eq!(backend.request_timeout(), HTTP_TIMEOUT);
}

/// A recorded stop reports the recorded reason to work-phase checks while
/// keeping any in-flight request bounded by the remaining run budget.
#[rstest]
#[case::interrupted(StopReason::Interrupted)]
#[case::terminated(StopReason::Terminated)]
#[case::timed_out(StopReason::TimedOut)]
fn a_stopped_run_reports_the_recorded_reason_and_keeps_the_remaining_budget(
    #[case] reason: StopReason,
) {
    let control = RunControl::with_deadline(Instant::now() + Duration::from_secs(3));
    let _recorded = control.request_stop(reason);
    let backend = controlled_backend(&control);

    assert_eq!(backend.work_stopped_reason(), Some(reason));
    assert_eq!(backend.stopped_reason(), Some(reason));
    let timeout = backend.request_timeout();
    assert!(
        timeout <= Duration::from_secs(3) && timeout > Duration::ZERO,
        "the request timeout must stay inside the remaining budget: {timeout:?}"
    );
}

/// Cleanup clones disable the work-budget stop check and timeout clamp.
#[tokio::test(start_paused = true)]
async fn a_cleanup_clone_ignores_the_work_budget() {
    let control = RunControl::with_deadline(Instant::now() + Duration::from_secs(1));
    let backend = controlled_backend(&control).without_work_deadline();

    assert_eq!(backend.work_stopped_reason(), None);
    assert_eq!(backend.request_timeout(), HTTP_TIMEOUT);
}
