//! A `~/` identity expands through the orchestrator's injected environment.
//!
//! The same environment must reach the readiness probe, the rsync `--rsh`
//! shell, the workload hook and the remote command; a partial injection would
//! leave one of these reading the process-wide `HOME`.

use std::env::VarError;

use mockable::MockEnv;
use mriya::{RunOrchestrator, sync::Syncer};

use super::test_helpers::build_run_context;

/// Builds an environment that reports only `HOME`.
fn home_environment(home: &'static str) -> MockEnv {
    let mut env = MockEnv::new();
    env.expect_string()
        .returning(move |key| (key == "HOME").then(|| home.to_owned()));
    env.expect_raw().returning(move |key| {
        if key == "HOME" {
            Ok(home.to_owned())
        } else {
            Err(VarError::NotPresent)
        }
    });
    env
}

#[test]
fn the_orchestrator_expands_the_identity_through_its_injected_home() {
    let context = build_run_context().expect("the run fixture should build");
    // The fixture queues the readiness probe; rsync, the workload hook and the
    // remote command need one success each.
    context.runner.push_success();
    context.runner.push_success();
    context.runner.push_success();
    let syncer = Syncer::new(context.sync_config.clone(), context.runner.clone())
        .expect("the sync configuration should validate");
    let orchestrator = RunOrchestrator::new(context.backend.clone(), syncer)
        .with_env(home_environment("/home/tester"))
        .with_pre_workload_command("echo pre");
    let runtime = tokio::runtime::Runtime::new().expect("the async runtime should start");

    runtime
        .block_on(async {
            orchestrator
                .execute(&context.request, &context.source, "echo ok")
                .await
        })
        .expect("the run should succeed");

    let invocations = context.runner.invocations();
    let rsync = invocations
        .iter()
        .find(|invocation| invocation.program == context.sync_config.rsync_bin)
        .expect("rsync should be recorded");
    let rsync_command = rsync.command_string();
    assert!(
        rsync_command.contains("/home/tester/.ssh/id_ed25519"),
        "the rsync --rsh must expand the identity: {rsync_command}"
    );

    let ssh: Vec<String> = invocations
        .iter()
        .filter(|invocation| invocation.program == context.sync_config.ssh_bin)
        .map(mriya::test_support::CommandInvocation::command_string)
        .collect();
    assert_eq!(ssh.len(), 3, "probe, hook and remote command each use SSH");
    for command in &ssh {
        assert!(
            command.contains("/home/tester/.ssh/id_ed25519"),
            "every SSH call must expand the identity: {command}"
        );
    }
    assert!(
        ssh.iter().any(|command| command.contains("echo pre")),
        "the workload hook must be one of the SSH calls"
    );
    assert!(
        ssh.iter().any(|command| command.contains("echo ok")),
        "the remote command must be one of the SSH calls"
    );
}
