//! The deadline-bounded raw SSH entry point really bounds its call.
//!
//! `Syncer::run_remote_raw_until` is public API, so it needs a behavioural
//! check that its deadline reaches the runner. The stub SSH executable sleeps
//! far past the deadline; without the bound the test would wait thirty seconds
//! and fail on its own elapsed-time assertion.

use std::time::{Duration, Instant};

use cap_std::{
    ambient_authority,
    fs::{Dir, Permissions, PermissionsExt},
};
use rstest::rstest;
use tempfile::TempDir;

use super::{
    super::{StreamingCommandRunner, SyncError, Syncer},
    fixtures::{base_config, networking},
};
use crate::{
    backend::InstanceNetworking,
    sync::SyncConfig,
    test_helpers::mock_env,
    test_support::ScriptedRunner,
};

/// A call that outlives its deadline is stopped and reported as such.
#[rstest]
fn run_remote_raw_until_stops_an_ssh_call_at_its_deadline(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let sandbox = TempDir::new().expect("the sandbox should be created");
    let dir = Dir::open_ambient_dir(sandbox.path(), ambient_authority())
        .expect("the sandbox should open");
    dir.write("ssh", "#!/bin/sh\nsleep 30\n")
        .expect("the stub should be written");
    dir.set_permissions("ssh", Permissions::from_mode(0o755))
        .expect("the stub should be executable");
    let config = SyncConfig {
        ssh_bin: sandbox.path().join("ssh").to_string_lossy().into_owned(),
        ..base_config
    };
    let syncer =
        Syncer::new(config, StreamingCommandRunner::default()).expect("config should validate");
    let started = Instant::now();

    let err = syncer
        .run_remote_raw_until(&networking, "true", started + Duration::from_millis(150))
        .expect_err("the stub ssh outlives its deadline");

    assert!(
        matches!(err, SyncError::DeadlineExceeded { .. }),
        "expected a deadline error, got {err:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the call must return near its deadline, took {:?}",
        started.elapsed()
    );
}

/// The bounded raw path expands a `~/` identity through the injected `HOME`.
#[rstest]
fn run_remote_raw_until_reads_home_from_the_injected_environment(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let config = SyncConfig {
        ssh_identity_file: Some(String::from("~/.ssh/id_ed25519")),
        ..base_config
    };
    let syncer = Syncer::new(config, runner.clone()).expect("config should validate");
    let env = mock_env(&[("HOME", "/home/tester")]);

    syncer
        .run_remote_raw_until_with_env(
            &networking,
            &super::super::BoundedRemoteCommand {
                command: "true",
                deadline: Instant::now() + Duration::from_secs(1),
            },
            &env,
        )
        .expect("the scripted call succeeds");

    let invocation = runner
        .invocations()
        .into_iter()
        .next()
        .expect("the bounded call should record one invocation");
    let command = invocation.command_string();
    assert!(
        command.contains("/home/tester/.ssh/id_ed25519"),
        "the injected HOME must expand the identity: {command}"
    );
}
