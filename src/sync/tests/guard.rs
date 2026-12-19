//! Tests that classify a verified-cache guard refusal by its token.
//!
//! The guard prints a per-invocation token, so only the invocation that built
//! the command can recognize its own refusal. A workload's own output must
//! never be reinterpreted as a cache setup failure.

use std::{
    ffi::OsString,
    sync::{Arc, Mutex},
};

use rstest::rstest;

use super::{
    super::*,
    fixtures::{base_config, networking},
};
use crate::test_support::ScriptedRunner;

/// The length of the simple UUID suffix in a guard token.
const GUARD_TOKEN_ID_LEN: usize = 32;
/// Prefix the guard uses for its per-invocation refusal token.
const GUARD_TOKEN_PREFIX: &str = "MRIYA_CACHE_GUARD=refused:";

/// A runner that echoes the command's token with a configured exit status.
///
/// It imitates both the verified-cache guard refusing to start and a workload
/// that copies the session token out of its command line and prints it.
#[derive(Clone, Debug)]
struct TokenEchoRunner {
    /// Token observed in the last command, including its UUID suffix.
    token: Arc<Mutex<Option<String>>>,
    /// Exit status the runner reports to the syncer.
    status: i32,
}

impl TokenEchoRunner {
    /// Builds an echo runner with no observed token yet.
    fn new(status: i32) -> Self {
        Self {
            token: Arc::new(Mutex::new(None)),
            status,
        }
    }

    /// Returns the token captured from the command, if one was run.
    fn token(&self) -> String {
        self.token
            .lock()
            .expect("the token capture should not be poisoned")
            .clone()
            .expect("the command must have carried a token")
    }
}

impl CommandRunner for TokenEchoRunner {
    fn run(&self, _program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        let token = extract_guard_token(args);
        *self
            .token
            .lock()
            .expect("the token capture should not be poisoned") = Some(token.clone());
        Ok(CommandOutput {
            code: Some(self.status),
            stdout: String::new(),
            stderr: token,
        })
    }
}

/// Extracts the complete per-invocation token from the remote command.
fn extract_guard_token(args: &[OsString]) -> String {
    let command = args
        .last()
        .map_or_else(String::new, |arg| arg.to_string_lossy().into_owned());
    let suffix = command
        .split(GUARD_TOKEN_PREFIX)
        .nth(1)
        .expect("the guard preamble must embed a token prefix");
    let id: String = suffix.chars().take_while(char::is_ascii_hexdigit).collect();
    format!("{GUARD_TOKEN_PREFIX}{id}")
}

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
    status: i32,
    command: &str,
) -> (Result<RemoteCommandOutput, SyncError>, String) {
    let runner = TokenEchoRunner::new(status);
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
        super::super::remote_command::CACHE_GUARD_REFUSAL_STATUS,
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

/// A workload that prints the session token is still a workload when it exits
/// with its own status rather than the guard's reserved refusal status.
#[rstest]
fn a_workload_printing_the_session_token_keeps_its_own_status(
    base_config: SyncConfig,
    networking: crate::backend::InstanceNetworking,
) {
    let (result, expected) =
        run_with_token_echo(base_config, &networking, 7, "printf '%s' \"$0\"; exit 7");
    let output = result.expect("a workload status is not a cache setup failure");

    assert_eq!(
        output.exit_code,
        Some(7),
        "the workload's own status must survive"
    );
    assert!(
        output.stderr.contains(&expected),
        "the workload output must survive: {output:?}"
    );
    assert_eq!(
        expected.len(),
        GUARD_TOKEN_PREFIX.len() + GUARD_TOKEN_ID_LEN,
        "the token must be the complete session token"
    );
}
