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
/// Prefix the guard uses for its started marker.
const GUARD_STARTED_PREFIX: &str = "MRIYA_CACHE_GUARD=started:";

/// The outcome the echo runner imitates.
#[derive(Clone, Copy, Debug)]
enum EchoOutcome {
    /// The guard refused before the workload started.
    GuardRefusal,
    /// The guard started the workload, which exited with this status.
    Workload(i32),
    /// A workload that echoes the session's started marker on both streams.
    WorkloadEchoingStarted(i32),
    /// The guard refused after SSH logged the sent command containing both
    /// marker literals.
    GuardRefusalEchoingCommand,
}

impl EchoOutcome {
    /// Returns the exit status the simulated remote command reports.
    const fn status(self) -> i32 {
        match self {
            Self::GuardRefusal | Self::GuardRefusalEchoingCommand => {
                super::super::remote_command::CACHE_GUARD_REFUSAL_STATUS
            }
            Self::Workload(status) | Self::WorkloadEchoingStarted(status) => status,
        }
    }

    /// Reports whether the guard's started marker precedes the workload output.
    const fn is_started(self) -> bool {
        matches!(self, Self::Workload(_) | Self::WorkloadEchoingStarted(_))
    }

    /// Reports whether the workload echoes the started marker on both streams.
    const fn echoes_started(self) -> bool { matches!(self, Self::WorkloadEchoingStarted(_)) }

    /// Reports whether SSH debug output echoes the sent command before refusal.
    const fn echoes_command(self) -> bool { matches!(self, Self::GuardRefusalEchoingCommand) }
}

/// A runner that echoes the command's markers and reports a configured status.
///
/// It imitates both the verified-cache guard refusing to start and a workload
/// that copies the session token out of its command line and prints it after
/// the guard has started.
#[derive(Clone, Debug)]
struct TokenEchoRunner {
    /// Token observed in the last command, including its UUID suffix.
    token: Arc<Mutex<Option<String>>>,
    /// Complete remote command observed in the last call.
    command: Arc<Mutex<Option<String>>>,
    /// Outcome the runner imitates.
    outcome: EchoOutcome,
}

impl TokenEchoRunner {
    /// Builds an echo runner with no observed token yet.
    fn new(outcome: EchoOutcome) -> Self {
        Self {
            token: Arc::new(Mutex::new(None)),
            command: Arc::new(Mutex::new(None)),
            outcome,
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

    /// Returns the complete remote command observed in the last call.
    fn command(&self) -> String {
        self.command
            .lock()
            .expect("the command capture should not be poisoned")
            .clone()
            .expect("a command must have been run")
    }
}

impl CommandRunner for TokenEchoRunner {
    fn run(&self, _program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        let command = args
            .last()
            .map_or_else(String::new, |arg| arg.to_string_lossy().into_owned());
        let token = extract_marker(&command, GUARD_TOKEN_PREFIX);
        let started = extract_marker(&command, GUARD_STARTED_PREFIX);
        *self
            .token
            .lock()
            .expect("the token capture should not be poisoned") = Some(token.clone());
        *self
            .command
            .lock()
            .expect("the command capture should not be poisoned") = Some(command.clone());
        let (stdout, stderr) = if !self.outcome.is_started() {
            let stderr = if self.outcome.echoes_command() {
                format!("debug1: Sending command: {command}\n{token}")
            } else {
                token
            };
            (String::new(), stderr)
        } else if self.outcome.echoes_started() {
            (format!("{started}\n"), format!("{started}\n{started}\n"))
        } else {
            (String::new(), format!("{started}\n{token}"))
        };
        Ok(CommandOutput {
            code: Some(self.outcome.status()),
            stdout,
            stderr,
        })
    }
}

/// Extracts the complete per-invocation marker with `prefix` from `command`.
fn extract_marker(command: &str, prefix: &str) -> String {
    let suffix = command
        .split(prefix)
        .nth(1)
        .expect("the guard preamble must embed the requested marker");
    let id: String = suffix.chars().take_while(char::is_ascii_hexdigit).collect();
    format!("{prefix}{id}")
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
