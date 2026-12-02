//! Retry, identity and failure-path tests for the readiness gate.

use std::{env::VarError, ffi::OsString, time::Duration};

use rstest::rstest;

use super::{
    super::fixtures::{base_config, networking},
    SHORT_POLICY,
    syncer,
};
use crate::{
    backend::InstanceNetworking,
    sync::{
        SshReadinessError,
        SshReadinessPolicy,
        SyncConfig,
        SyncError,
        readiness::DEFAULT_IDENTITY_DESCRIPTION,
    },
    test_helpers::{mock_env, mock_env_with_raw},
    test_support::ScriptedRunner,
};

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
        .wait_for_authenticated_ssh_with_policy(&networking, SHORT_POLICY)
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
        .wait_for_authenticated_ssh_with_policy(&networking, policy)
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
        .wait_for_authenticated_ssh_with_policy(&networking, SHORT_POLICY)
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
