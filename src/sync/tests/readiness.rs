//! Tests for the authenticated SSH readiness gate.
//!
//! The gate is exercised against the production `Syncer` and the shared
//! scripted runner, so the assertions describe the real argument list, retry
//! order and diagnostics rather than a fake gate's idea of them.

use std::{
    env::VarError,
    ffi::OsString,
    time::{Duration, Instant},
};

use rstest::rstest;

use super::{
    super::*,
    fixtures::{base_config, networking},
};
use crate::{
    backend::InstanceNetworking,
    sync::readiness::DEFAULT_IDENTITY_DESCRIPTION,
    test_helpers::{mock_env, mock_env_with_raw},
    test_support::ScriptedRunner,
};

/// A short policy keeps a timeout scenario fast while still retrying.
const SHORT_POLICY: SshReadinessPolicy =
    SshReadinessPolicy::new(Duration::from_millis(1), Duration::from_millis(100));

/// Builds a syncer over `runner` with `config`.
///
/// Configuration validation is fallible, so the helper propagates the error
/// rather than panicking: each calling test body unwraps, where a failure is
/// that test's verdict and carries its own line.
fn syncer(
    config: SyncConfig,
    runner: &ScriptedRunner,
) -> Result<Syncer<ScriptedRunner>, SyncError> {
    Syncer::new(config, runner.clone())
}

/// Two failed authentications are retried, and only status 0 ends the wait.
#[rstest]
#[tokio::test(start_paused = true)]
async fn retries_authentication_failures_until_the_configured_user_can_log_in(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_output(Some(255), "", "Permission denied (publickey).\n");
    runner.push_output(Some(255), "", "Permission denied (publickey).\n");
    runner.push_success();
    let syncer = syncer(base_config, &runner).expect("config should validate");

    syncer
        .wait_for_authenticated_ssh(&networking, SHORT_POLICY)
        .await
        .expect("the third probe should authenticate");

    let invocations = runner.invocations();
    assert_eq!(
        invocations.len(),
        3,
        "each failed probe must be retried once"
    );
    for invocation in &invocations {
        assert_eq!(
            invocation.program, "ssh",
            "the probe must use the configured ssh binary"
        );
        assert_eq!(
            invocation.args.last(),
            Some(&OsString::from("true")),
            "the probe must run a no-op command"
        );
        let rendered = invocation.command_string();
        assert!(
            rendered.contains("ubuntu@127.0.0.1"),
            "the probe must authenticate as the configured user: {rendered}"
        );
        assert!(
            rendered.contains("-p 2222"),
            "the probe must use the reported SSH port: {rendered}"
        );
    }
    assert_eq!(runner.deadlines().len(), 3, "every probe is bounded");
}

/// The timeout names the user, identity, attempt count and last failure.
#[rstest]
#[tokio::test(start_paused = true)]
async fn reports_the_user_identity_and_last_failure_at_the_deadline(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    for _ in 0..64 {
        runner.push_output(Some(255), "", "Permission denied (publickey).\n");
    }
    let syncer = syncer(base_config, &runner).expect("config should validate");
    let policy = SshReadinessPolicy::new(Duration::from_millis(1), Duration::from_millis(20));

    let err = syncer
        .wait_for_authenticated_ssh(&networking, policy)
        .await
        .expect_err("authentication never succeeds");

    match &err {
        SshReadinessError::Timeout(timeout) => {
            assert_eq!(timeout.user, "ubuntu");
            assert_eq!(timeout.host, "127.0.0.1");
            assert_eq!(timeout.port, 2222);
            assert!(
                timeout.identity.contains("id_ed25519"),
                "the configured identity must be named: {}",
                timeout.identity
            );
            assert!(timeout.attempts > 0, "the attempt count must be reported");
            assert!(
                timeout.elapsed <= timeout.timeout,
                "a full-budget timeout cannot report more elapsed time than its budget"
            );
            assert!(
                timeout.last_probe.contains("exit status 255"),
                "the last status must be reported: {}",
                timeout.last_probe
            );
            assert!(
                timeout.last_probe.contains("Permission denied"),
                "the last stderr must be reported: {}",
                timeout.last_probe
            );
        }
        other @ SshReadinessError::Command { .. } => {
            panic!("expected a timeout, got {other:?}")
        }
    }

    let rendered = err.to_string();
    assert!(
        rendered.contains("ubuntu@127.0.0.1:2222"),
        "the message must name the user and destination: {rendered}"
    );
    assert!(
        rendered.contains("id_ed25519"),
        "the message must name the identity: {rendered}"
    );
}

/// A runner deadline that stops a probe early reports the elapsed time, not
/// the full policy budget.
#[rstest]
#[tokio::test(start_paused = true)]
async fn an_early_runner_deadline_reports_the_elapsed_time(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_error(SyncError::DeadlineExceeded {
        program: String::from("ssh"),
        stop_note: String::new(),
    });
    let syncer = syncer(base_config, &runner).expect("config should validate");
    let policy = SshReadinessPolicy::new(Duration::from_millis(1), Duration::from_secs(300));

    let err = syncer
        .wait_for_authenticated_ssh(&networking, policy)
        .await
        .expect_err("the runner stopped the only probe");

    match &err {
        SshReadinessError::Timeout(timeout) => {
            assert!(
                timeout.elapsed < Duration::from_secs(1),
                "the elapsed time must reflect the early stop, got {:?}",
                timeout.elapsed
            );
            assert_eq!(timeout.timeout, Duration::from_secs(300));
        }
        other @ SshReadinessError::Command { .. } => {
            panic!("expected a timeout, got {other:?}")
        }
    }
    let rendered = err.to_string();
    assert!(
        rendered.contains("ran for"),
        "the message must report the elapsed time: {rendered}"
    );
}

/// A runner that ignores the deadline and reports success after the budget.
#[derive(Clone, Debug, Default)]
struct LateSuccessRunner;

impl CommandRunner for LateSuccessRunner {
    fn run(&self, _program: &str, _args: &[OsString]) -> Result<CommandOutput, SyncError> {
        // The default `run_until` calls this method, so sleeping past the
        // gate's budget models a runner that honours no per-call deadline and
        // then reports success outside it.
        std::thread::sleep(Duration::from_millis(50));
        Ok(CommandOutput {
            code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        })
    }
}

/// A success returned after the gate deadline is not accepted as readiness.
#[rstest]
#[tokio::test]
async fn a_success_returned_after_the_deadline_is_not_acceptance(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let syncer = Syncer::new(base_config, LateSuccessRunner).expect("config should validate");
    let policy = SshReadinessPolicy::new(Duration::from_millis(1), Duration::from_millis(20));

    let err = syncer
        .wait_for_authenticated_ssh(&networking, policy)
        .await
        .expect_err("a success observed after the deadline must not be accepted");

    match &err {
        SshReadinessError::Timeout(timeout) => {
            assert_eq!(timeout.attempts, 1, "the late success ends the gate");
            assert!(
                timeout.elapsed >= Duration::from_millis(50),
                "the elapsed time must show the overrun: {:?}",
                timeout.elapsed
            );
        }
        other @ SshReadinessError::Command { .. } => {
            panic!("expected a timeout, got {other:?}")
        }
    }
}

/// A runner that could not stop its probe group reports that warning.
#[rstest]
#[tokio::test(start_paused = true)]
async fn a_cleanup_warning_is_reported_in_the_timeout(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_error(SyncError::DeadlineExceeded {
        program: String::from("ssh"),
        stop_note: String::from(" (could not stop the process group: missing)"),
    });
    let syncer = syncer(base_config, &runner).expect("config should validate");

    let err = syncer
        .wait_for_authenticated_ssh(&networking, SHORT_POLICY)
        .await
        .expect_err("the runner stopped the only probe");

    match &err {
        SshReadinessError::Timeout(timeout) => {
            assert!(
                timeout
                    .cleanup_warning
                    .contains("could not stop the process group"),
                "the cleanup warning must survive the timeout: {:?}",
                timeout.cleanup_warning
            );
            assert_eq!(
                timeout.last_probe, "no completed probe",
                "the warning must stay separate from the last probe"
            );
        }
        other @ SshReadinessError::Command { .. } => {
            panic!("expected a timeout, got {other:?}")
        }
    }
    assert!(
        err.to_string().contains("could not stop the process group"),
        "the rendered diagnostic must include the warning: {err}"
    );
}

/// No attempt starts once the overall deadline has passed.
#[rstest]
#[tokio::test(start_paused = true)]
async fn starts_no_attempt_after_the_deadline_has_passed(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_exit_code(255);
    runner.push_exit_code(255);
    let syncer = syncer(base_config, &runner).expect("config should validate");
    let policy = SshReadinessPolicy::new(Duration::from_secs(5), Duration::from_millis(10));

    let err = syncer
        .wait_for_authenticated_ssh(&networking, policy)
        .await
        .expect_err("the budget cannot cover a second interval");

    assert!(
        matches!(err, SshReadinessError::Timeout(_)),
        "expected a timeout, got {err:?}"
    );
    assert_eq!(
        runner.invocations().len(),
        1,
        "a probe must not start after the deadline"
    );
}

/// Each attempt's deadline stays inside the gate's own budget.
#[rstest]
#[tokio::test(start_paused = true)]
async fn bounds_each_attempt_by_the_remaining_budget(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_exit_code(255);
    runner.push_exit_code(255);
    runner.push_success();
    let syncer = syncer(base_config, &runner).expect("config should validate");
    let policy = SshReadinessPolicy::new(Duration::from_millis(1), Duration::from_millis(50));
    let started = Instant::now();

    syncer
        .wait_for_authenticated_ssh(&networking, policy)
        .await
        .expect("the third probe should authenticate");

    let deadlines = runner.deadlines();
    assert_eq!(deadlines.len(), 3, "every attempt records its own bound");
    // The gate's absolute bound. The quarter-second tolerance covers the real
    // time spent entering the async call and resolving the identity, which the
    // paused clock does not advance; a runner given a one-second deadline
    // instead of the 50 ms budget still fails this assertion.
    let bound = started + policy.timeout() + Duration::from_millis(250);
    for deadline in deadlines {
        assert!(
            deadline <= bound,
            "an attempt deadline must stay inside the gate's budget"
        );
    }
}

/// The identity description names the expanded file, or the default search.
#[rstest]
fn identity_description_names_the_configured_file_or_the_default_search(base_config: SyncConfig) {
    let env = mock_env(&[("HOME", "/home/tester")]);
    let runner = ScriptedRunner::new();
    let configured = syncer(base_config.clone(), &runner).expect("config should validate");
    assert_eq!(
        configured
            .identity_description(&env)
            .expect("the injected HOME is decodable"),
        "/home/tester/.ssh/id_ed25519"
    );

    let default_config = SyncConfig {
        ssh_identity_file: None,
        ..base_config
    };
    let defaulted_syncer = syncer(default_config, &runner).expect("config should validate");
    assert_eq!(
        defaulted_syncer
            .identity_description(&env)
            .expect("an absent identity needs no HOME"),
        DEFAULT_IDENTITY_DESCRIPTION
    );
}

/// An undecodable `HOME` fails the gate before any probe starts.
#[rstest]
#[tokio::test(start_paused = true)]
async fn an_undecodable_home_is_reported_before_any_probe(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let config = SyncConfig {
        ssh_identity_file: Some(String::from("~/keys/id")),
        ..base_config
    };
    let runner = ScriptedRunner::new();
    let syncer = syncer(config, &runner).expect("config should validate");
    let env = mock_env_with_raw(|_| Err(VarError::NotUnicode(OsString::from("/home/\u{fffd}"))));

    let err = syncer
        .wait_for_authenticated_ssh_with_env(&networking, SHORT_POLICY, &env)
        .await
        .expect_err("the identity cannot be expanded");

    match err {
        SshReadinessError::Command {
            source: SyncError::HomeUnavailable { .. },
        } => {}
        other => panic!("expected the HOME failure to be preserved, got {other:?}"),
    }
    assert!(
        runner.invocations().is_empty(),
        "identity resolution must fail before any probe runs"
    );
}

/// A spawn failure is reported immediately rather than retried.
#[rstest]
#[tokio::test(start_paused = true)]
async fn a_spawn_failure_is_reported_without_retrying(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.fail_next_spawn("ssh", "simulated spawn failure");
    let syncer = syncer(base_config, &runner).expect("config should validate");

    let err = syncer
        .wait_for_authenticated_ssh(&networking, SHORT_POLICY)
        .await
        .expect_err("a probe that cannot start is not a readiness result");

    assert!(
        matches!(
            err,
            SshReadinessError::Command {
                source: SyncError::Spawn { .. }
            }
        ),
        "expected the spawn failure to be preserved, got {err:?}"
    );
    assert_eq!(
        runner.invocations().len(),
        1,
        "a spawn failure must not be retried"
    );
}
