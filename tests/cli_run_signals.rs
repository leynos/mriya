//! Behavioural tests for real signals, run deadlines and forced exits.
//!
//! Each case starts the ordinary `mriya` binary in an isolated environment
//! whose provider proxy holds the first HTTPS request open. The run is parked
//! inside its first provider call, where a real `SIGINT` or `SIGTERM`, the run
//! budget, or a second signal decides the process status.

use rstest::rstest;

/// Shared assertions for a stopped run: the process status, whether a provider
/// request was held, and a required diagnostic fragment.
#[cfg(unix)]
fn assert_stopped_with(
    output: &signal_proxy::SignalOutput,
    expected_status: i32,
    diagnostic: &str,
) {
    assert_eq!(
        output.status_code, expected_status,
        "unexpected exit status; stdout: {}; stderr: {}",
        output.stdout, output.stderr
    );
    assert!(
        output.held_connection,
        "the stop must arrive while a provider request is held open"
    );
    assert!(
        output.stderr.contains(diagnostic),
        "stderr must contain `{diagnostic}`: {}",
        output.stderr
    );
}

#[cfg(unix)]
#[path = "common/signal_proxy.rs"]
mod signal_proxy;

#[path = "common/test_binary.rs"]
mod test_binary;

/// Starts a run with `timeout_seconds`, sends `signals`, and captures its
/// output.
#[cfg(unix)]
fn run_with_signals(
    timeout_seconds: &str,
    signals: &[rustix::process::Signal],
) -> signal_proxy::SignalOutput {
    let options = ["--timeout-seconds", timeout_seconds];
    let run = signal_proxy::SignalRun::start(&options)
        .expect("the isolated signal run should be prepared");
    run.run(signals)
}

/// Real `SIGINT` and `SIGTERM` delivered to the `mriya` binary during a held
/// provider request exit with the shell-conventional signal statuses.
#[cfg(unix)]
#[rstest]
#[case::sigint(rustix::process::Signal::INT, 130)]
#[case::sigterm(rustix::process::Signal::TERM, 143)]
fn cli_run_exits_with_the_signal_status_after_a_real_signal(
    #[case] signal: rustix::process::Signal,
    #[case] expected: i32,
) {
    let output = run_with_signals("2", &[signal]);
    assert_stopped_with(&output, expected, "run stopped");
}

/// A run whose time budget expires during a held provider request exits 124.
#[cfg(unix)]
#[test]
fn cli_run_exits_with_124_when_the_run_budget_expires() {
    let output = run_with_signals("1", &[]);
    assert_stopped_with(&output, 124, "run timeout reached");
}

/// A second real signal forces exit with the first stop status and prints the
/// run tag and residual resources from the diagnostic inventory.
#[cfg(unix)]
#[test]
fn cli_run_a_second_signal_forces_exit_with_the_first_status() {
    let output = run_with_signals(
        "60",
        &[rustix::process::Signal::INT, rustix::process::Signal::INT],
    );

    assert_eq!(
        output.status_code, 130,
        "the first signal's status must decide the forced exit; stdout: {}; stderr: {}",
        output.stdout, output.stderr
    );
    assert!(
        output.stderr.contains("second signal received"),
        "the forced exit should print its diagnostic; stderr: {}",
        output.stderr
    );
    assert!(
        output.stderr.contains("mriya-run-"),
        "the diagnostic should name the run tag; stderr: {}",
        output.stderr
    );
    assert!(
        output.stderr.contains("residual resources"),
        "the diagnostic should list residual resources; stderr: {}",
        output.stderr
    );
}
