//! Bounded-command wrapper tests.
//!
//! The wrapper must report a deadline stop distinctly from any status the
//! workload chose, so these tests execute the generated shell rather than
//! matching its text.

use std::{
    process::Command,
    time::{Duration, Instant},
};

use crate::sync::{DEADLINE_MARKER, WRAPPER_TIMEOUT_EXIT_STATUS, bounded_command};

/// Runs `command` under the bounded wrapper and returns its status and stderr.
fn run_wrapped(command: &str, budget: Duration) -> (Option<i32>, String) {
    let deadline = Instant::now()
        .checked_add(budget)
        .expect("the deadline should be representable");
    let wrapped = bounded_command(command, deadline);
    let output = Command::new("sh")
        .arg("-c")
        .arg(wrapped)
        .output()
        .expect("the wrapper should run");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// A workload that exits with a status of its own keeps that status.
#[test]
fn a_failing_workload_keeps_its_own_status() {
    let (status, stderr) = run_wrapped("exit 3", Duration::from_secs(30));

    assert_eq!(status, Some(3));
    assert!(!stderr.contains(DEADLINE_MARKER), "{stderr}");
}

/// A workload that chooses the wrapper's dead status is not misreported.
#[test]
fn a_workload_exit_of_124_is_not_a_deadline_stop() {
    let (status, stderr) = run_wrapped("exit 124", Duration::from_secs(30));

    assert_eq!(status, Some(124));
    assert!(!stderr.contains(DEADLINE_MARKER), "{stderr}");
}

/// A workload that exits with the wrapper's sentinel status is still its own
/// failure, because it wrote the marker file and never printed the marker.
#[test]
fn a_workload_exit_of_the_sentinel_status_is_not_a_deadline_stop() {
    let (status, stderr) = run_wrapped(
        &format!("exit {WRAPPER_TIMEOUT_EXIT_STATUS}"),
        Duration::from_secs(30),
    );

    assert_eq!(status, Some(WRAPPER_TIMEOUT_EXIT_STATUS));
    assert!(!stderr.contains(DEADLINE_MARKER), "{stderr}");
}

/// A workload exceeding its budget reports the wrapper's sentinel and marker.
#[test]
fn an_overrunning_workload_reports_the_wrapper_sentinel() {
    let (status, stderr) = run_wrapped("sleep 10", Duration::from_millis(300));

    assert_eq!(status, Some(WRAPPER_TIMEOUT_EXIT_STATUS));
    assert!(stderr.contains(DEADLINE_MARKER), "{stderr}");
}

/// A successful workload reports zero.
#[test]
fn a_successful_workload_reports_zero() {
    let (status, stderr) = run_wrapped("true", Duration::from_secs(30));

    assert_eq!(status, Some(0));
    assert!(!stderr.contains(DEADLINE_MARKER), "{stderr}");
}

/// An exhausted budget starts no workload at all.
#[test]
fn an_expired_deadline_starts_nothing() {
    let past = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .expect("a past instant");
    let wrapped = bounded_command("exit 7", past);

    assert!(wrapped.contains(DEADLINE_MARKER), "{wrapped}");
    assert_eq!(
        run_wrapped("exit 7", Duration::ZERO),
        (
            Some(WRAPPER_TIMEOUT_EXIT_STATUS),
            format!("{DEADLINE_MARKER}\n")
        )
    );
}
