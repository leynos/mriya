//! Tests for the success-requiring raw SSH entry point.
//!
//! `Syncer::run_remote_raw_checked_with_env` turns a non-zero remote exit into
//! a single [`SyncError`] so a domain caller can report it without naming the
//! transport error type. These cases pin the success path, both failure
//! statuses, and the transport-error pass-through.

use rstest::rstest;

use super::{
    super::{RemoteCommandOutput, SyncError, Syncer},
    fixtures::{base_config, networking},
};
use crate::{
    backend::InstanceNetworking,
    sync::SyncConfig,
    test_helpers::mock_env,
    test_support::ScriptedRunner,
};

/// Scripts a runner with `setup`, invokes the checked raw call, and returns
/// the result alongside the recorded runner.
fn checked_call(
    config: SyncConfig,
    networking: &InstanceNetworking,
    setup: impl FnOnce(&ScriptedRunner),
) -> (ScriptedRunner, Result<RemoteCommandOutput, SyncError>) {
    let runner = ScriptedRunner::new();
    setup(&runner);
    let syncer = Syncer::new(config, runner.clone()).expect("config should validate");
    let env = mock_env(&[("HOME", "/home/tester")]);
    let result = syncer.run_remote_raw_checked_with_env(networking, "probe", &env);
    (runner, result)
}

#[rstest]
fn a_zero_exit_returns_the_captured_output(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let (runner, result) = checked_call(base_config, &networking, |runner| {
        runner.push_output(Some(0), "measured\n", "");
    });

    let output = result.expect("a zero exit is a successful checked call");
    assert_eq!(output.exit_code, Some(0));
    assert_eq!(output.stdout, "measured\n");
    assert_eq!(
        runner.invocations().len(),
        1,
        "the hook runs over exactly one SSH call"
    );
}

#[rstest]
#[case::non_zero(Some(7), "7")]
#[case::missing_status(None, "unknown")]
fn a_non_zero_exit_becomes_a_command_failure_naming_the_ssh_binary(
    base_config: SyncConfig,
    networking: InstanceNetworking,
    #[case] code: Option<i32>,
    #[case] expected_status_text: &str,
) {
    let (_, result) = checked_call(base_config, &networking, |runner| {
        runner.push_output(code, "partial", "hook stderr");
    });

    match result.expect_err("a non-zero hook exit must fail") {
        SyncError::CommandFailure {
            program,
            status,
            status_text,
            stderr,
        } => {
            assert_eq!(program, "ssh");
            assert_eq!(status, code);
            assert_eq!(status_text, expected_status_text);
            assert_eq!(stderr, "hook stderr");
        }
        other => panic!("expected CommandFailure, got {other:?}"),
    }
}

#[rstest]
fn a_transport_failure_is_propagated_unchanged(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let (_, result) = checked_call(base_config, &networking, |runner| {
        runner.fail_next_spawn("ssh", "denied");
    });

    assert!(
        matches!(result, Err(SyncError::Spawn { .. })),
        "a spawn failure must not be rewritten as a command failure: {result:?}"
    );
}
