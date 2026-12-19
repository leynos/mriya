//! Tests that classify a verified-cache guard refusal by its token.
//!
//! The guard prints a per-invocation token, so only the invocation that built
//! the command can recognize its own refusal. A workload's own output must
//! never be reinterpreted as a cache setup failure.

use rstest::rstest;

use super::{
    super::*,
    fixtures::{base_config, networking},
    guard_echo::{
        EchoOutcome,
        GUARD_STARTED_PREFIX,
        GUARD_TOKEN_ID_LEN,
        GUARD_TOKEN_PREFIX,
        StartupStderr,
        TokenEchoRunner,
    },
};
use crate::test_support::ScriptedRunner;

/// A required-cache routing for a run whose cache was verified at `/dev/sdb`.
fn required_routing() -> CacheRouting {
    CacheRouting::Required {
        device: String::from("/dev/sdb"),
    }
}

/// A syncer whose SSH arguments do not depend on the process environment.
fn syncer_without_identity<R: CommandRunner>(base_config: SyncConfig, runner: R) -> Syncer<R> {
    let config = SyncConfig {
        ssh_identity_file: None,
        ..base_config
    };
    Syncer::new(config, runner).expect("config should validate")
}

/// Runs a command through a token-echoing runner and returns the token seen.
fn run_with_token_echo(
    base_config: SyncConfig,
    networking: &crate::backend::InstanceNetworking,
    outcome: EchoOutcome,
    command: &str,
) -> (Result<RemoteCommandOutput, SyncError>, String) {
    let runner = TokenEchoRunner::new(outcome);
    let syncer = syncer_without_identity(base_config, runner.clone());
    let routing = required_routing();
    let call = CachedRemoteCommand {
        command,
        routing: &routing,
    };
    let result = syncer.run_remote_with_cache_env(networking, &call, &mockable::DefaultEnv);
    (result, runner.token())
}

#[rstest]
fn a_real_guard_refusal_is_a_cache_setup_failure(
    base_config: SyncConfig,
    networking: crate::backend::InstanceNetworking,
) {
    let (result, expected) = run_with_token_echo(
        base_config,
        &networking,
        EchoOutcome::GuardRefusal,
        "exit 7",
    );
    let err = result.expect_err("a guard refusal must not be reported as a workload status");

    assert!(
        matches!(
            err,
            SyncError::CacheSetup { ref message } if message.contains(&expected)
        ),
        "the refusal must carry the full token {expected}; unexpected error: {err}"
    );
    assert_eq!(
        expected.len(),
        GUARD_TOKEN_PREFIX.len() + GUARD_TOKEN_ID_LEN,
        "the refusal must include the UUID suffix"
    );
}

/// SSH debug output can quote the sent command, which contains both marker
/// literals, before the real refusal line. Only a complete protocol line
/// counts, so the refusal is still reported as a cache setup failure.
#[rstest]
fn ssh_debug_command_does_not_hide_a_guard_refusal(
    base_config: SyncConfig,
    networking: crate::backend::InstanceNetworking,
) {
    let runner = TokenEchoRunner::new(EchoOutcome::GuardRefusalEchoingCommand);
    let syncer = syncer_without_identity(base_config, runner.clone());
    let routing = required_routing();
    let call = CachedRemoteCommand {
        command: "cargo test",
        routing: &routing,
    };
    let result = syncer.run_remote_with_cache_env(&networking, &call, &mockable::DefaultEnv);
    let expected = runner.token();
    let command = runner.command();
    assert!(
        command.contains(&expected) && command.contains(GUARD_STARTED_PREFIX),
        "the sent command must contain both marker literals: {command}"
    );
    let err = result.expect_err("the debug-logged command must not look like a started workload");
    assert!(
        matches!(err, SyncError::CacheSetup { ref message } if message.contains(&expected)),
        "the refusal must carry the token {expected}; unexpected error: {err}"
    );
}

/// A refusal remains a cache setup failure when an SSH startup file writes
/// stderr without a trailing newline before the guard runs.
#[rstest]
fn ssh_rc_unterminated_stderr_does_not_hide_a_guard_refusal(
    base_config: SyncConfig,
    networking: crate::backend::InstanceNetworking,
) {
    let runner = TokenEchoRunner::new(EchoOutcome::GuardRefusalAfterUnterminatedStderr);
    let syncer = syncer_without_identity(base_config, runner.clone());
    let routing = required_routing();
    let call = CachedRemoteCommand {
        command: "cargo test",
        routing: &routing,
    };
    let result = syncer.run_remote_with_cache_env(&networking, &call, &mockable::DefaultEnv);
    let expected = runner.token();
    let err = result.expect_err("a framed refusal must not become a workload status");
    assert!(
        matches!(err, SyncError::CacheSetup { ref message } if message.contains(&expected)),
        "the refusal must carry the token {expected}; unexpected error: {err}"
    );
}

/// The started marker survives an unterminated SSH startup stderr record, so
/// a workload that prints the refusal token and exits 125 keeps its status.
#[rstest]
fn ssh_rc_unterminated_stderr_does_not_hide_the_started_marker(
    base_config: SyncConfig,
    networking: crate::backend::InstanceNetworking,
) {
    let (result, expected) = run_with_token_echo(
        base_config,
        &networking,
        EchoOutcome::WorkloadPrintingRefusalAfterUnterminatedStderr(
            super::super::remote_command::CACHE_GUARD_REFUSAL_STATUS,
        ),
        "printf '%s' \"$0\"",
    );
    let output = result.expect("the started guard must keep the workload status");
    assert_eq!(
        output.exit_code,
        Some(super::super::remote_command::CACHE_GUARD_REFUSAL_STATUS),
        "the workload status must survive an unterminated SSH stderr prefix"
    );
    assert!(
        output.stderr.contains(&expected),
        "the workload's refusal-marker copy must survive: {output:?}"
    );
    assert!(
        !output.stderr.contains(GUARD_STARTED_PREFIX),
        "the guard's started marker must still be stripped: {output:?}"
    );
}

#[rstest]
#[case::failure(1)]
#[case::distinct(7)]
#[case::reserved(125)]
fn a_workload_printing_the_static_marker_keeps_its_exit_status(
    base_config: SyncConfig,
    networking: crate::backend::InstanceNetworking,
    #[case] status: i32,
) {
    let runner = ScriptedRunner::new();
    runner.push_output(Some(status), "MRIYA_CACHE_GUARD=refused", "");
    let syncer = syncer_without_identity(base_config, runner);
    let routing = required_routing();
    let call = CachedRemoteCommand {
        command: "cargo test",
        routing: &routing,
    };

    let output = syncer
        .run_remote_with_cache_env(&networking, &call, &mockable::DefaultEnv)
        .expect("a workload status is not a cache setup failure");

    assert_eq!(
        output.exit_code,
        Some(status),
        "the workload status must survive regardless of the static marker"
    );
    assert_eq!(
        output.stdout, "MRIYA_CACHE_GUARD=refused",
        "the workload output must survive"
    );
}

/// A workload that prints the session token is still a workload, including
/// when it exits with the guard's reserved status.
#[rstest]
#[case::distinct(7)]
#[case::reserved(125)]
fn a_workload_printing_the_session_token_keeps_its_own_status(
    base_config: SyncConfig,
    networking: crate::backend::InstanceNetworking,
    #[case] status: i32,
) {
    let (result, expected) = run_with_token_echo(
        base_config,
        &networking,
        EchoOutcome::Workload(status),
        "printf '%s' \"$0\"",
    );
    let output = result.expect("a workload status is not a cache setup failure");

    assert_eq!(
        output.exit_code,
        Some(status),
        "the workload's own status must survive"
    );
    assert!(
        output.stderr.contains(&expected),
        "the workload output must survive: {output:?}"
    );
    assert!(
        !output.stderr.contains(GUARD_STARTED_PREFIX),
        "the guard's started marker must be stripped: {output:?}"
    );
    assert_eq!(
        expected.len(),
        GUARD_TOKEN_PREFIX.len() + GUARD_TOKEN_ID_LEN,
        "the token must be the complete session token"
    );
}

/// Removing the framed protocol record preserves exact startup and workload
/// stderr bytes, including an empty stream and an unterminated startup line.
#[rstest]
#[case::empty(StartupStderr::Empty, "")]
#[case::terminated(StartupStderr::Terminated, "notice: ssh rc banner\nworkload-err\n")]
#[case::unterminated(StartupStderr::Unterminated, "notice: ssh rc bannerworkload-err\n")]
fn guard_framing_preserves_exact_stderr(
    base_config: SyncConfig,
    networking: crate::backend::InstanceNetworking,
    #[case] startup: StartupStderr,
    #[case] expected_stderr: &str,
) {
    let (result, _) = run_with_token_echo(
        base_config,
        &networking,
        EchoOutcome::WorkloadWithStartup(startup),
        "true",
    );
    let output = result.expect("a started guard must keep the workload status");
    assert_eq!(output.exit_code, Some(0), "the workload must succeed");
    assert_eq!(
        output.stderr, expected_stderr,
        "protocol framing must not change the captured stderr bytes"
    );
}

/// A workload that echoes the started marker on both streams keeps its output,
/// while only the guard's first protocol marker is removed from stderr.
#[rstest]
#[case::distinct(7)]
#[case::reserved(125)]
fn a_workload_printing_the_started_marker_on_both_streams_keeps_it(
    base_config: SyncConfig,
    networking: crate::backend::InstanceNetworking,
    #[case] status: i32,
) {
    let (result, _) = run_with_token_echo(
        base_config,
        &networking,
        EchoOutcome::WorkloadEchoingStarted(status),
        "printf '%s' \"$0\"",
    );
    let output = result.expect("a workload status is not a cache setup failure");

    assert_eq!(
        output.exit_code,
        Some(status),
        "the workload's own status must survive"
    );
    assert_eq!(
        output
            .stderr
            .lines()
            .filter(|line| line.starts_with(GUARD_STARTED_PREFIX))
            .count(),
        1,
        "the guard marker must be removed once while the workload's stderr copy survives: {output:?}"
    );
    assert_eq!(
        output
            .stdout
            .lines()
            .filter(|line| line.starts_with(GUARD_STARTED_PREFIX))
            .count(),
        1,
        "the workload's stdout marker must survive: {output:?}"
    );
}
