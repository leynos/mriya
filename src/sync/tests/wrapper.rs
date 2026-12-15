//! Bounded-command wrapper tests.
//!
//! The wrapper must report a deadline stop distinctly from any status the
//! workload chose, so these tests execute the generated shell rather than
//! matching its text. A marker only classifies the result as a complete line,
//! because a workload can quote the nonce mid-line by printing the process
//! table, and the wrapper starts each marker on a fresh line so a workload's
//! unterminated standard error cannot swallow it.

use std::{
    process::Command,
    time::{Duration, Instant},
};

use crate::sync::{
    WRAPPER_TIMEOUT_EXIT_STATUS,
    WrapperChannel,
    WrapperOutcome,
    remote_command::WRAPPER_FAILURE_EXIT_STATUS,
    wrapper_channel,
};

/// Runs one wrapper channel and returns its status, stderr and classification.
fn run_channel(channel: &WrapperChannel) -> (Option<i32>, String, WrapperOutcome) {
    let output = Command::new("sh")
        .arg("-c")
        .arg(&channel.command)
        // The generated wrapper selects `${SHELL:-/bin/sh}`; pin it so an
        // operator's own shell choice cannot change what the test exercises.
        .env("SHELL", "/bin/sh")
        .output()
        .expect("the wrapper should run");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let outcome = channel.classify(crate::sync::CommandResult {
        code: output.status.code(),
        stderr: &stderr,
    });
    (output.status.code(), stderr, outcome)
}

/// Runs `command` under a fresh wrapper and returns its classification.
fn run_wrapped(command: &str, budget: Duration) -> (Option<i32>, String, WrapperOutcome) {
    let deadline = Instant::now()
        .checked_add(budget)
        .expect("the deadline should be representable");
    run_channel(&wrapper_channel(command, deadline))
}

/// A workload that exits with a status of its own keeps that status.
#[test]
fn a_failing_workload_keeps_its_own_status() {
    let (status, stderr, outcome) = run_wrapped("exit 3", Duration::from_secs(30));

    assert_eq!(status, Some(3));
    assert_eq!(outcome, WrapperOutcome::WorkloadFinished);
    assert!(!stderr.contains("lifetime exceeded"), "{stderr}");
}

/// A workload that chooses the wrapper's dead status is not misreported.
#[test]
fn a_workload_exit_of_124_is_not_a_deadline_stop() {
    let (status, _stderr, outcome) = run_wrapped("exit 124", Duration::from_secs(30));

    assert_eq!(status, Some(124));
    assert_eq!(outcome, WrapperOutcome::WorkloadFinished);
}

/// A workload that exits with the wrapper's sentinel status is its own failure.
#[test]
fn a_workload_exit_of_the_sentinel_status_is_not_a_deadline_stop() {
    let (status, _stderr, outcome) = run_wrapped(
        &format!("exit {WRAPPER_TIMEOUT_EXIT_STATUS}"),
        Duration::from_secs(30),
    );

    assert_eq!(status, Some(WRAPPER_TIMEOUT_EXIT_STATUS));
    assert_eq!(outcome, WrapperOutcome::WorkloadFinished);
}

/// A workload that exits with the wrapper's failure status is its own result.
///
/// The status alone cannot identify the wrapper's exit path, so an ordinary
/// workload keeps it; only the marker line reports a wrapper failure.
#[test]
fn a_workload_exit_of_the_failure_status_is_not_a_wrapper_failure() {
    let (status, stderr, outcome) = run_wrapped(
        &format!("exit {WRAPPER_FAILURE_EXIT_STATUS}"),
        Duration::from_secs(30),
    );

    assert_eq!(status, Some(WRAPPER_FAILURE_EXIT_STATUS));
    assert!(!stderr.contains("mriya: "), "{stderr}");
    assert_eq!(outcome, WrapperOutcome::WorkloadFinished);
}

/// A workload cannot spoof the deadline marker, because it does not know the
/// per-invocation nonce the wrapper prints.
#[test]
fn a_workload_cannot_spoof_the_deadline_marker() {
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(30))
        .expect("the deadline should be representable");
    let channel = wrapper_channel(
        &format!(
            "printf 'mriya: command lifetime exceeded\\n' >&2; exit {WRAPPER_TIMEOUT_EXIT_STATUS}"
        ),
        deadline,
    );

    let (status, stderr, outcome) = run_channel(&channel);

    assert_eq!(status, Some(WRAPPER_TIMEOUT_EXIT_STATUS));
    assert!(
        !stderr.contains(&channel.deadline_marker),
        "the workload must not be able to print the nonce: {stderr}"
    );
    assert_eq!(outcome, WrapperOutcome::WorkloadFinished);
}

/// A workload exceeding its budget reports the wrapper's deadline marker.
#[test]
fn an_overrunning_workload_reports_the_wrapper_sentinel() {
    let (status, stderr, outcome) = run_wrapped("sleep 10", Duration::from_millis(300));

    assert_eq!(status, Some(WRAPPER_TIMEOUT_EXIT_STATUS));
    assert!(stderr.contains("command lifetime exceeded "), "{stderr}");
    assert_eq!(outcome, WrapperOutcome::DeadlineExceeded);
}

/// A TERM-ignoring descendant is still stopped at the deadline.
///
/// The descendant writes a marker only after the budget has passed. If the
/// wrapper stopped just the workload shell, the descendant would outlive it
/// and the marker would appear.
#[test]
fn the_deadline_stops_a_term_ignoring_descendant() {
    let marker_dir = tempfile::TempDir::new().expect("a temporary directory");
    let marker = marker_dir.path().join("survivor");
    let command = format!(
        "sh -c 'trap \"\" TERM; sleep 1; echo survived > {}' & wait",
        marker.display()
    );

    let (status, _stderr, outcome) = run_wrapped(&command, Duration::from_millis(300));

    assert_eq!(status, Some(WRAPPER_TIMEOUT_EXIT_STATUS));
    assert_eq!(outcome, WrapperOutcome::DeadlineExceeded);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        !marker.exists(),
        "a descendant that ignored TERM survived the deadline"
    );
}

/// A missing `timeout` binary is a wrapper failure, not an expiry.
#[test]
fn a_missing_timeout_binary_is_a_wrapper_failure() {
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(30))
        .expect("the deadline should be representable");
    let channel = wrapper_channel("true", deadline);
    // Replace the real `timeout` with one that cannot start.
    let command = channel
        .command
        .replace("timeout --signal", "definitely-not-timeout --signal");
    let broken = WrapperChannel { command, ..channel };

    let (status, _stderr, outcome) = run_channel(&broken);

    assert_eq!(outcome, WrapperOutcome::WrapperFailed);
    assert_ne!(status, Some(WRAPPER_TIMEOUT_EXIT_STATUS));
}

/// A successful workload reports zero.
#[test]
fn a_successful_workload_reports_zero() {
    let (status, _stderr, outcome) = run_wrapped("true", Duration::from_secs(30));

    assert_eq!(status, Some(0));
    assert_eq!(outcome, WrapperOutcome::WorkloadFinished);
}

/// An unbounded command has no markers and must never be a wrapper failure.
#[test]
fn an_unbounded_result_is_a_workload_result() {
    let channel = crate::sync::unbounded_channel("true");

    let result = |code, stderr| crate::sync::CommandResult { code, stderr };
    assert_eq!(
        channel.classify(result(Some(0), "")),
        WrapperOutcome::WorkloadFinished
    );
    assert_eq!(
        channel.classify(result(Some(252), "mriya: deadline wrapper failed")),
        WrapperOutcome::WorkloadFinished
    );
    assert_eq!(
        channel.classify(result(Some(251), "mriya: command lifetime exceeded ")),
        WrapperOutcome::WorkloadFinished
    );
}

/// An exhausted budget starts no workload at all.
#[test]
fn an_expired_deadline_starts_nothing() {
    let past = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .expect("a past instant");
    let channel = wrapper_channel("exit 7", past);

    let (status, stderr, outcome) = run_channel(&channel);

    assert_eq!(status, Some(WRAPPER_TIMEOUT_EXIT_STATUS));
    assert!(stderr.contains(&channel.deadline_marker), "{stderr}");
    assert_eq!(outcome, WrapperOutcome::DeadlineExceeded);
}

/// A successful workload that quotes the failure marker mid-line is not a
/// wrapper failure.
///
/// The wrapper carries its failure nonce in its own command line, so a
/// workload that dumps the process table to stderr prints the nonce mid-line.
/// Only a whole marker line identifies the wrapper's exit path; matching the
/// substring would report a failure for a workload that succeeded.
#[test]
fn a_workload_quoting_the_failure_marker_mid_line_succeeds() {
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(30))
        .expect("the deadline should be representable");
    let channel = wrapper_channel("ps -eww -o args= >&2; exit 0", deadline);

    let (status, stderr, outcome) = run_channel(&channel);

    assert_eq!(status, Some(0));
    assert!(
        stderr.contains(&channel.failure_marker),
        "the workload must quote the nonce mid-line: {stderr}"
    );
    assert!(
        !stderr.lines().any(|line| line == channel.failure_marker),
        "no line may equal the marker: {stderr}"
    );
    assert_eq!(outcome, WrapperOutcome::WorkloadFinished);
}

/// A deadline marker after unterminated stderr is still recognised.
///
/// The workload leaves stderr without a trailing newline, then overruns its
/// budget. The wrapper's printf must start the marker on a fresh line;
/// otherwise the marker would be glued to the workload's text and the
/// classification would miss the deadline stop.
#[test]
fn a_marker_after_an_unterminated_stderr_line_is_recognised() {
    let deadline = Instant::now()
        .checked_add(Duration::from_millis(300))
        .expect("the deadline should be representable");
    let channel = wrapper_channel("printf partial >&2; sleep 10", deadline);

    let (status, stderr, outcome) = run_channel(&channel);

    assert_eq!(status, Some(WRAPPER_TIMEOUT_EXIT_STATUS));
    assert!(
        stderr.lines().any(|line| line == channel.deadline_marker),
        "the deadline marker must occupy its own line: {stderr:?}"
    );
    assert_eq!(outcome, WrapperOutcome::DeadlineExceeded);
}
