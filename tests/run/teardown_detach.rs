//! A failed readiness wait detaches the cache volume before teardown.
//!
//! Deleting an instance can delete an attached volume, so a configured cache
//! must be detached first. If the detach fails, the instance is retained
//! rather than risking the volume.

use std::time::Duration;

use mriya::{AccessReadiness, RunError, RunOrchestrator, sync::Syncer};

use super::test_helpers::build_run_context;

/// Builds an orchestrator with a short readiness policy and a cache volume.
fn volume_context() -> super::test_helpers::RunContext {
    let mut context = build_run_context().expect("the run fixture should build");
    context.request.volume_id = Some(String::from("vol-cache"));
    context
}

#[test]
fn a_readiness_failure_detaches_the_volume_before_teardown() {
    let context = volume_context();
    for _ in 0..64 {
        context.runner.push_front_exit_code(255);
    }
    let syncer = Syncer::new(context.sync_config.clone(), context.runner.clone())
        .expect("the sync configuration should validate");
    let orchestrator = RunOrchestrator::new(context.backend.clone(), syncer)
        .with_ssh_readiness_policy(AccessReadiness::new(Duration::from_millis(20)));
    let runtime = tokio::runtime::Runtime::new().expect("the async runtime should start");

    runtime
        .block_on(async {
            orchestrator
                .execute(&context.request, &context.source, "echo ok")
                .await
        })
        .expect_err("authentication never succeeds");

    assert_eq!(context.backend.detach_calls(), 1);
    assert_eq!(context.backend.destroy_calls(), 1);
}

#[test]
fn a_failed_detach_retains_the_instance() {
    let context = volume_context();
    context.backend.fail_on_detach();
    for _ in 0..64 {
        context.runner.push_front_exit_code(255);
    }
    let syncer = Syncer::new(context.sync_config.clone(), context.runner.clone())
        .expect("the sync configuration should validate");
    let orchestrator = RunOrchestrator::new(context.backend.clone(), syncer)
        .with_ssh_readiness_policy(AccessReadiness::new(Duration::from_millis(20)));
    let runtime = tokio::runtime::Runtime::new().expect("the async runtime should start");

    let err = runtime
        .block_on(async {
            orchestrator
                .execute(&context.request, &context.source, "echo ok")
                .await
        })
        .expect_err("authentication never succeeds");

    assert!(matches!(err, RunError::SshReadiness { .. }));
    assert_eq!(context.backend.detach_calls(), 1);
    assert_eq!(
        context.backend.destroy_calls(),
        0,
        "the instance must be retained while the volume is attached"
    );
    assert!(
        err.to_string().contains("retained"),
        "the error must explain the retention: {err}"
    );
}
