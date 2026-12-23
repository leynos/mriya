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

use rstest::rstest;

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

/// A workload's own exit status is reported verbatim and never misclassified.
///
/// The status alone cannot identify the wrapper's exit path, so ordinary
/// workloads keep 0, an arbitrary failure, `timeout`'s 124, the wrapper's
/// sentinel and the wrapper's failure status alike. Only a whole nonce marker
/// line reports a wrapper outcome.
#[rstest]
#[case::zero(0)]
#[case::failing(3)]
#[case::timeout_status(124)]
#[case::sentinel_status(WRAPPER_TIMEOUT_EXIT_STATUS)]
#[case::failure_status(WRAPPER_FAILURE_EXIT_STATUS)]
fn a_workload_exit_status_is_reported_verbatim(#[case] code: i32) {
    let (status, stderr, outcome) = run_wrapped(&format!("exit {code}"), Duration::from_secs(30));

    assert_eq!(status, Some(code));
    assert_eq!(outcome, WrapperOutcome::WorkloadFinished);
    assert!(!stderr.contains("mriya: "), "{stderr}");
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

/// Returns a command whose TERM-ignoring descendant records its own start and
/// writes `survivor` after one second, with both paths shell-quoted.
fn descendant_command(started: &std::path::Path, survivor: &std::path::Path) -> String {
    let escaped_started = shell_escape::unix::escape(
        started
            .to_str()
            .expect("the started marker path is UTF-8")
            .into(),
    );
    let escaped_survivor = shell_escape::unix::escape(
        survivor
            .to_str()
            .expect("the survivor marker path is UTF-8")
            .into(),
    );
    format!(
        concat!(
            "sh -c 'trap \"\" TERM; echo started > \"$1\"; sleep 1; ",
            "echo survived > \"$2\"' sh {started} {survivor} & wait"
        ),
        started = escaped_started,
        survivor = escaped_survivor
    )
}

/// A TERM-ignoring descendant is still stopped at the deadline.
///
/// The descendant records that it started before the budget expires and
/// writes `survivor` only after the budget has passed. The no-timeout control
/// proves the same command can write both markers, so the timeout case fails
/// only if the descendant actually survived the deadline.
#[test]
fn the_deadline_stops_a_term_ignoring_descendant() {
    let marker_dir = tempfile::TempDir::new().expect("a temporary directory");
    let started = marker_dir.path().join("started");
    let survivor = marker_dir.path().join("survivor");
    let command = descendant_command(&started, &survivor);

    let (status, _, outcome) = run_wrapped(&command, Duration::from_millis(500));

    assert_eq!(status, Some(WRAPPER_TIMEOUT_EXIT_STATUS));
    assert_eq!(outcome, WrapperOutcome::DeadlineExceeded);
    assert!(
        started.exists(),
        "the descendant must start before the deadline to exercise cleanup"
    );
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        !survivor.exists(),
        "a descendant that ignored TERM survived the deadline"
    );

    let control_dir = tempfile::TempDir::new().expect("a temporary directory");
    let control_started = control_dir.path().join("started");
    let control_survivor = control_dir.path().join("survivor");
    let control = descendant_command(&control_started, &control_survivor);
    let (control_status, _, control_outcome) = run_wrapped(&control, Duration::from_secs(30));

    assert_eq!(
        control_status,
        Some(0),
        "the control descendant should finish normally"
    );
    assert_eq!(control_outcome, WrapperOutcome::WorkloadFinished);
    assert!(
        control_started.exists() && control_survivor.exists(),
        "without a deadline the descendant must write both markers"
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

/// A deadline marker after unterminated stderr is still recognized.
///
/// The workload leaves stderr without a trailing newline, then overruns its
/// budget. The wrapper's printf must start the marker on a fresh line;
/// otherwise the marker would be glued to the workload's text and the
/// classification would miss the deadline stop.
#[test]
fn a_marker_after_an_unterminated_stderr_line_is_recognized() {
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

/// A marker line with the other path's status is still a workload result.
///
/// A marker is trusted only when the exit status matches its own wrapper
/// path: failure is 252 and a deadline stop is 251. A workload exiting with
/// the opposite sentinel and a stray matching line must not be reclassified as
/// a wrapper failure or a deadline stop.
#[derive(Clone, Copy)]
enum MarkerLines {
    /// The deadline marker occupies a line.
    Deadline,
    /// The failure marker occupies a line.
    Failure,
}

#[rstest]
#[case::failure_marker_without_its_status(
    MarkerLines::Failure,
    Some(0),
    WrapperOutcome::WorkloadFinished
)]
#[case::failure_marker_with_timeout_status(
    MarkerLines::Failure,
    Some(WRAPPER_TIMEOUT_EXIT_STATUS),
    WrapperOutcome::WorkloadFinished
)]
#[case::deadline_marker_without_its_status(
    MarkerLines::Deadline,
    Some(0),
    WrapperOutcome::WorkloadFinished
)]
#[case::deadline_marker_with_failure_status(
    MarkerLines::Deadline,
    Some(WRAPPER_FAILURE_EXIT_STATUS),
    WrapperOutcome::WorkloadFinished
)]
#[case::failure_marker_with_its_status(
    MarkerLines::Failure,
    Some(WRAPPER_FAILURE_EXIT_STATUS),
    WrapperOutcome::WrapperFailed
)]
#[case::deadline_marker_with_its_status(
    MarkerLines::Deadline,
    Some(WRAPPER_TIMEOUT_EXIT_STATUS),
    WrapperOutcome::DeadlineExceeded
)]
fn a_marker_counts_only_with_its_own_sentinel_status(
    #[case] lines: MarkerLines,
    #[case] code: Option<i32>,
    #[case] expected: WrapperOutcome,
) {
    let deadline_marker = String::from("mriya: command lifetime exceeded nonce");
    let failure_marker = String::from("mriya: deadline wrapper failed nonce");
    let channel = WrapperChannel {
        command: String::new(),
        deadline_marker: deadline_marker.clone(),
        failure_marker: failure_marker.clone(),
    };
    let mut stderr = String::new();
    match lines {
        MarkerLines::Deadline => stderr.push_str(&deadline_marker),
        MarkerLines::Failure => stderr.push_str(&failure_marker),
    }
    stderr.push('\n');

    let outcome = channel.classify(crate::sync::CommandResult {
        code,
        stderr: &stderr,
    });

    assert_eq!(outcome, expected);
}

/// A marker with the right status but no matching line stays a workload.
///
/// The status alone cannot authenticate the wrapper; a workload that picks
/// either sentinel without the nonce line must keep its status.
#[rstest]
#[case::deadline_status_without_marker(WRAPPER_TIMEOUT_EXIT_STATUS)]
#[case::failure_status_without_marker(WRAPPER_FAILURE_EXIT_STATUS)]
fn a_sentinel_status_without_its_marker_line_is_a_workload_result(#[case] code: i32) {
    let channel = WrapperChannel {
        command: String::new(),
        deadline_marker: String::from("mriya: command lifetime exceeded nonce"),
        failure_marker: String::from("mriya: deadline wrapper failed nonce"),
    };

    let outcome = channel.classify(crate::sync::CommandResult {
        code: Some(code),
        stderr: "",
    });

    assert_eq!(outcome, WrapperOutcome::WorkloadFinished);
}
