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

/// A runner that imitates the verified-cache guard refusing to start.
///
/// It captures the token embedded in the command so a test can assert the
/// classifier matched the complete per-invocation token, including the UUID
/// suffix, rather than only a prefix.
#[derive(Clone, Debug)]
struct RefusingGuard {
    /// Token observed in the last command, including its UUID suffix.
    token: Arc<Mutex<Option<String>>>,
}

impl RefusingGuard {
    /// Builds a guard capture with no observed token yet.
    fn new() -> Self {
        Self {
            token: Arc::new(Mutex::new(None)),
        }
    }

    /// Returns the token captured from the command, if one was run.
    fn token(&self) -> Option<String> {
        self.token
            .lock()
            .expect("the token capture should not be poisoned")
            .clone()
    }
}

impl CommandRunner for RefusingGuard {
    fn run(&self, _program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        let command = args
            .last()
            .map_or_else(String::new, |arg| arg.to_string_lossy().into_owned());
        // The guard preamble embeds the per-invocation token; echo the whole
        // token back the way the real guard does.
        let suffix = command
            .split("MRIYA_CACHE_GUARD=refused:")
            .nth(1)
            .expect("the guard preamble must embed a token prefix");
        let id: String = suffix.chars().take_while(char::is_ascii_hexdigit).collect();
        let token = format!("MRIYA_CACHE_GUARD=refused:{id}");
        *self
            .token
            .lock()
            .expect("the token capture should not be poisoned") = Some(token.clone());
        Ok(CommandOutput {
            code: Some(1),
            stdout: String::new(),
            stderr: token,
        })
    }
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

#[rstest]
fn a_real_guard_refusal_is_a_cache_setup_failure(
    base_config: SyncConfig,
    networking: crate::backend::InstanceNetworking,
) {
    let guard = RefusingGuard::new();
    let syncer = syncer_without_identity(base_config, guard.clone());
    let routing = required_routing();
    let call = CachedRemoteCommand {
        command: "exit 7",
        routing: &routing,
    };

    let err = syncer
        .run_remote_with_cache_env(&networking, &call, &mockable::DefaultEnv)
        .expect_err("a guard refusal must not be reported as a workload status");

    let expected = guard
        .token()
        .expect("the guard preamble must have been executed");
    assert!(
        matches!(
            err,
            SyncError::CacheSetup { ref message } if message.contains(&expected)
        ),
        "the refusal must carry the full token {expected}; unexpected error: {err}"
    );
    assert_eq!(
        expected.len(),
        "MRIYA_CACHE_GUARD=refused:".len() + GUARD_TOKEN_ID_LEN,
        "the refusal must include the UUID suffix"
    );
}

#[rstest]
#[case::failure(1)]
#[case::distinct(7)]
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
        "the workload status must survive even when it matches the guard's own exit code"
    );
    assert_eq!(
        output.stdout, "MRIYA_CACHE_GUARD=refused",
        "the workload output must survive"
    );
}
