//! Stop classification at the end of a controlled readiness wait.

use rstest::rstest;

use crate::{
    backend::ReadinessWait,
    run_control::{RunControl, StopReason},
    scaleway::lifecycle::timeout_or_stopped,
};

/// A stop recorded during the final TCP attempt keeps its reason instead of
/// being reported as a readiness-budget timeout.
#[rstest]
#[case::sigint(StopReason::Interrupted)]
#[case::sigterm(StopReason::Terminated)]
#[case::timeout(StopReason::TimedOut)]
fn a_recorded_stop_is_returned_after_the_deadline(#[case] reason: StopReason) {
    let control = RunControl::new();
    let _recorded = control.request_stop(reason);

    assert_eq!(
        timeout_or_stopped(&control),
        ReadinessWait::Stopped(reason),
        "the recorded stop must survive the deadline classifier"
    );
}

/// With no recorded stop, reaching the deadline is a budget timeout.
#[test]
fn no_recorded_stop_reports_a_budget_timeout() {
    let control = RunControl::new();

    assert_eq!(
        timeout_or_stopped(&control),
        ReadinessWait::TimedOut,
        "the budget timeout must not be labelled as a stop"
    );
}
