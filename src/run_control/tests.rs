//! Unit tests for stop-reason recording, deadlines, and inventory.

use std::time::{Duration, Instant};

use super::*;

/// The first stop reason wins and is never replaced.
#[test]
fn the_first_stop_reason_is_recorded_once() {
    let control = RunControl::new();

    assert_eq!(
        control.request_stop(StopReason::Interrupted),
        StopReason::Interrupted
    );
    assert_eq!(
        control.request_stop(StopReason::Terminated),
        StopReason::Interrupted
    );
    assert_eq!(control.stop_reason(), Some(StopReason::Interrupted));
    assert_eq!(
        control.request_stop(StopReason::TimedOut),
        StopReason::Interrupted
    );
}

/// Stop reasons map to shell-compatible exit statuses.
#[test]
fn stop_reasons_map_to_shell_statuses() {
    assert_eq!(StopReason::Interrupted.exit_status(), 130);
    assert_eq!(StopReason::Terminated.exit_status(), 143);
    assert_eq!(StopReason::TimedOut.exit_status(), 124);
}

/// Returns an instant a millisecond in the past.
fn past_deadline() -> Instant {
    Instant::now()
        .checked_sub(Duration::from_millis(1))
        .expect("the instant stays representable")
}

/// A passed deadline records a timeout reason.
#[test]
fn a_passed_deadline_records_a_timeout() {
    let control = RunControl::with_deadline(past_deadline());

    assert_eq!(control.poll_stop(), Some(StopReason::TimedOut));
    assert_eq!(control.stop_reason(), Some(StopReason::TimedOut));
}

/// An asynchronous waiter wakes when a stop is requested.
#[tokio::test]
async fn stopped_waits_for_a_requested_stop() {
    let control = RunControl::new();
    let waiter = control.clone();

    let handle = tokio::spawn(async move { waiter.stopped().await });
    let _recorded = control.request_stop(StopReason::Terminated);

    assert_eq!(
        handle.await.expect("waiter should finish"),
        StopReason::Terminated
    );
}

/// The diagnostic summary names the context and every known resource.
#[test]
fn diagnostic_summary_lists_context_and_resources() {
    let control = RunControl::new();
    control.set_run_context("mriya-run-abc", "project-1", "fr-par-1");
    control.record_resource("instance", "srv-1");
    control.record_resource("volume", "vol-1");
    control.record_resource("instance", "srv-1");
    let _recorded = control.request_stop(StopReason::Interrupted);

    let summary = control.diagnostic_summary();

    for expected in [
        "interrupted by SIGINT",
        "mriya-run-abc",
        "project-1",
        "fr-par-1",
        "instance srv-1",
        "volume vol-1",
    ] {
        assert!(summary.contains(expected), "missing {expected}: {summary}");
    }
    assert_eq!(control.known_resources().len(), 2);
}
