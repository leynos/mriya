//! Tests for the deadline runner's four call policies.

use std::{
    ffi::OsString,
    time::{Duration, Instant},
};

use rstest::rstest;

use super::super::*;

/// Builds arguments that print one word.
fn echo_args() -> Vec<OsString> {
    vec![
        OsString::from("-c"),
        OsString::from("printf out && printf err 1>&2"),
    ]
}

#[rstest]
#[case::forwarding(false, false)]
#[case::captured(true, false)]
#[case::forwarding_with_env(false, true)]
#[case::captured_with_env(true, true)]
fn every_deadline_policy_runs_a_quick_command(#[case] captured: bool, #[case] removed: bool) {
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(60))
        .expect("a future deadline");
    let runner = DeadlineCommandRunner::new(deadline);
    let args = echo_args();
    let output = match (captured, removed) {
        (false, false) => runner.run("sh", &args),
        (true, false) => runner.run_captured("sh", &args),
        (false, true) => runner.run_with_env("sh", &args, &["HOME"]),
        (true, true) => runner.run_captured_with_env("sh", &args, &["HOME"]),
    }
    .expect("the command should run");

    assert_eq!(output.code, Some(0));
    assert_eq!(output.stdout, "out");
    assert_eq!(output.stderr, "err");
}

#[rstest]
#[case::captured(false, false)]
#[case::captured_quietly(true, false)]
#[case::with_env(false, true)]
#[case::captured_with_env(true, true)]
fn every_streaming_policy_captures_a_quick_command(#[case] captured: bool, #[case] removed: bool) {
    let runner = StreamingCommandRunner::default();
    let args = echo_args();
    let output = match (captured, removed) {
        (false, false) => runner.run("sh", &args),
        (true, false) => runner.run_captured("sh", &args),
        (false, true) => runner.run_with_env("sh", &args, &["HOME"]),
        (true, true) => runner.run_captured_with_env("sh", &args, &["HOME"]),
    }
    .expect("the command should run");

    assert_eq!(output.code, Some(0));
    assert_eq!(output.stdout, "out");
    assert_eq!(output.stderr, "err");
}

#[test]
fn a_missing_program_is_a_spawn_error() {
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(60))
        .expect("a future deadline");
    let runner = DeadlineCommandRunner::new(deadline);

    let err = runner
        .run("definitely-not-a-program", &[])
        .expect_err("a missing program must fail");

    assert!(matches!(err, SyncError::Spawn { .. }), "{err:?}");
}

#[test]
fn a_streaming_missing_program_is_a_spawn_error() {
    let err = StreamingCommandRunner::default()
        .run("definitely-not-a-program", &[])
        .expect_err("a missing program must fail");

    assert!(matches!(err, SyncError::Spawn { .. }), "{err:?}");
}
