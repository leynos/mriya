//! The init format command expands a `~/` identity through the injected HOME.

use std::env::VarError;

use mockable::MockEnv;
use mriya::{InitOrchestrator, sync::Syncer};

use super::test_helpers::{build_init_context, ledger_for};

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
fn the_format_command_uses_the_orchestrator_environment() {
    let context = build_init_context().expect("the init fixture should build");
    // The fixture queues the readiness probe; the format command needs one
    // success.
    context.runner.push_success();
    let syncer = Syncer::new(context.sync_config.clone(), context.runner.clone())
        .expect("the sync configuration should validate");
    let orchestrator = InitOrchestrator::new(
        context.backend.clone(),
        syncer,
        context.config_store.clone(),
    )
    .with_env(home_environment("/home/tester"));
    let runtime = tokio::runtime::Runtime::new().expect("the async runtime should start");

    runtime
        .block_on(async {
            orchestrator
                .execute(
                    &context.request,
                    &ledger_for(&context.request),
                    &mriya::Cancellation::never(),
                )
                .await
        })
        .expect("the init workflow should succeed");

    let format = context
        .runner
        .invocations()
        .into_iter()
        .find(|invocation| invocation.command_string().contains("mkfs.ext4"))
        .expect("the format command should be recorded");
    let command = format.command_string();
    assert!(
        command.contains("/home/tester/.ssh/id_ed25519"),
        "the format command must expand the injected identity: {command}"
    );
}
