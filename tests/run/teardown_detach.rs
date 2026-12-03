//! A failed readiness wait detaches the cache volume before teardown.
//!
//! Deleting an instance can delete an attached volume, so a configured cache
//! must be detached first. If the detach fails, the instance is retained
//! rather than risking the volume.

use std::time::Duration;

use anyhow::Result;
use mriya::{AccessReadiness, RunError, RunOrchestrator, sync::Syncer};
use rstest::{fixture, rstest};

use super::test_helpers::{RunContext, RunContextResult, build_run_context};

/// A run context with a cache volume and a short readiness budget.
#[fixture]
fn volume_context() -> RunContextResult {
    let mut context = build_run_context()?;
    context.request.volume_id = Some(String::from("vol-cache"));
    Ok(context)
}

/// Builds the orchestrator with the short readiness policy.
fn orchestrator(
    context: &super::test_helpers::RunContext,
) -> RunOrchestrator<super::test_doubles::ScriptedBackend, mriya::test_support::ScriptedRunner> {
    let syncer = Syncer::new(context.sync_config.clone(), context.runner.clone())
        .expect("the sync configuration should validate");
    RunOrchestrator::new(context.backend.clone(), syncer)
        .with_ssh_readiness_policy(AccessReadiness::new(Duration::from_millis(20)))
}

#[rstest]
fn a_readiness_failure_detaches_the_volume_before_teardown(
    volume_context: RunContextResult,
) -> Result<()> {
    let context = volume_context?;
    assert_detach_precedes_destroy(&context);
    Ok(())
}

/// Runs the failing readiness gate and asserts the teardown order.
fn assert_detach_precedes_destroy(context: &RunContext) {
    for _ in 0..64 {
        context.runner.push_front_exit_code(255);
    }
    let runtime = tokio::runtime::Runtime::new().expect("the async runtime should start");

    runtime
        .block_on(async {
            orchestrator(context)
                .execute(&context.request, &context.source, "echo ok")
                .await
        })
        .expect_err("authentication never succeeds");

    assert_eq!(
        context.backend.events(),
        vec!["detach_volume", "destroy"],
        "the cache must be detached before the instance is destroyed"
    );
}

#[rstest]
fn a_failed_detach_retains_the_instance(volume_context: RunContextResult) -> Result<()> {
    let context = volume_context?;
    assert_failed_detach_retains(&context);
    Ok(())
}

/// Runs the failing readiness gate with a failing detach and asserts retention.
fn assert_failed_detach_retains(context: &RunContext) {
    context.backend.fail_on_detach();
    for _ in 0..64 {
        context.runner.push_front_exit_code(255);
    }
    let runtime = tokio::runtime::Runtime::new().expect("the async runtime should start");

    let err = runtime
        .block_on(async {
            orchestrator(context)
                .execute(&context.request, &context.source, "echo ok")
                .await
        })
        .expect_err("authentication never succeeds");

    assert!(matches!(err, RunError::SshReadiness { .. }));
    assert_eq!(
        context.backend.events(),
        vec!["detach_volume"],
        "the instance must be retained while the volume is attached"
    );
    assert_eq!(context.backend.destroy_calls(), 0);
    assert!(
        err.to_string().contains("retained"),
        "the error must explain the retention: {err}"
    );
}

#[rstest]
fn a_mount_transport_failure_with_a_failed_detach_retains_the_instance(
    volume_context: RunContextResult,
) -> Result<()> {
    let context = volume_context?;
    assert_mount_failure_retains(&context);
    Ok(())
}

/// Runs the mount transport failure with a failing detach and asserts retention.
fn assert_mount_failure_retains(context: &RunContext) {
    context.backend.fail_on_detach();
    // The fixture queues the readiness probe; the mount then reports an SSH
    // transport failure.
    context.runner.push_output(Some(255), "", "");
    let runtime = tokio::runtime::Runtime::new().expect("the async runtime should start");

    let err = runtime
        .block_on(async {
            orchestrator(context)
                .execute(&context.request, &context.source, "echo ok")
                .await
        })
        .expect_err("a mount transport failure aborts the run");

    assert!(matches!(err, RunError::CacheMount { .. }));
    assert_eq!(
        context.backend.events(),
        vec!["detach_volume"],
        "the instance must be retained while detachment is unconfirmed"
    );
    assert!(
        err.to_string()
            .contains("detachment could not be confirmed"),
        "the error must share the bootstrap detach note: {err}"
    );
}
