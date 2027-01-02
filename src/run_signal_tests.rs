//! Unit tests for the supervisor's first-signal and forced-exit rules.

use super::*;

/// A first signal records the stop reason without forcing an exit.
#[test]
fn first_signal_records_and_continues() {
    let control = RunControl::new();

    let action = handle_signal(&control, SignalEvent::Interrupt);

    assert_eq!(
        action,
        SupervisorAction::Record(StopReason::Interrupted),
        "the first signal must only record the reason"
    );
    assert_eq!(control.stop_reason(), Some(StopReason::Interrupted));
}

/// A second signal forces exit with the first stop reason's status.
#[test]
fn second_signal_forces_exit_with_the_first_status() {
    let control = RunControl::new();
    let _first = handle_signal(&control, SignalEvent::Terminate);

    let action = handle_signal(&control, SignalEvent::Interrupt);

    match action {
        SupervisorAction::ForceExit {
            reason,
            summary,
            status,
        } => {
            assert_eq!(reason, StopReason::Terminated);
            assert_eq!(status, 143);
            assert!(summary.contains("terminated by SIGTERM"), "{summary}");
        }
        other @ SupervisorAction::Record(_) => {
            panic!("expected a forced exit, got {other:?}")
        }
    }
}

/// The forced-exit summary names the first reason and inventory.
#[test]
fn forced_exit_summary_reports_the_first_reason_and_inventory() {
    let control = RunControl::new();
    control.set_run_context("mriya-run-1", "project", "zone");
    control.record_resource("instance", "srv-1");
    let _recorded = control.request_stop(StopReason::Terminated);

    let summary = format_forced_exit(StopReason::Terminated, &control);

    assert!(summary.contains("terminated by SIGTERM"), "{summary}");
    assert!(summary.contains("mriya-run-1"), "{summary}");
    assert!(summary.contains("instance srv-1"), "{summary}");
}

/// The forced-exit status is the first stop reason's status.
#[test]
fn forced_exit_uses_the_first_stop_status() {
    for (reason, expected) in [
        (StopReason::Interrupted, 130),
        (StopReason::Terminated, 143),
        (StopReason::TimedOut, 124),
    ] {
        assert_eq!(crate::exit_status::stop_exit_status(reason), expected);
    }
}
