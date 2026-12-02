//! A `~/` identity expands through the orchestrator's injected environment.

use std::{env::VarError, ffi::OsString};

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
    // The fixture queues the readiness probe; rsync and the remote command
    // need one success each.
    context.runner.push_success();
    context.runner.push_success();
    let syncer = Syncer::new(context.sync_config.clone(), context.runner.clone())
        .expect("the sync configuration should validate");
    let orchestrator = RunOrchestrator::new(context.backend.clone(), syncer)
        .with_env(home_environment("/home/tester"));
    let runtime = tokio::runtime::Runtime::new().expect("the async runtime should start");

    runtime
        .block_on(async {
            orchestrator
                .execute(&context.request, &context.source, "echo ok")
                .await
        })
        .expect("the run should succeed");

    let probe = context
        .runner
        .invocations()
        .into_iter()
        .find(|invocation| invocation.args.last() == Some(&OsString::from("true")))
        .expect("the readiness probe should be recorded");
    let command = probe.command_string();
    assert!(
        command.contains("/home/tester/.ssh/id_ed25519"),
        "the injected HOME must expand the identity: {command}"
    );
}
