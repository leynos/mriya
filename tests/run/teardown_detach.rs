//! Cleanup after a failure preserves a configured cache volume.
//!
//! Deleting an instance can delete an attached volume, so ownership-aware
//! cleanup detaches every retained volume first. When cleanup cannot verify
//! that, the run reports the residue instead of claiming the instance is gone.

use std::time::Duration;

use mriya::{AccessReadiness, RunCleanupFailure, RunError, RunOrchestrator, sync::Syncer};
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
    context: &RunContext,
) -> RunOrchestrator<super::test_doubles::ScriptedBackend, mriya::test_support::ScriptedRunner> {
    let syncer = Syncer::new(context.sync_config.clone(), context.runner.clone())
        .expect("the sync configuration should validate");
    RunOrchestrator::new(context.backend.clone(), syncer)
        .with_ssh_readiness_policy(AccessReadiness::new(Duration::from_millis(20)))
}

/// Runs the workflow and returns the error it reported.
fn run(context: &RunContext) -> RunError<super::test_doubles::ScriptedBackendError> {
    let runtime = tokio::runtime::Runtime::new().expect("the async runtime should start");
    runtime
        .block_on(async {
            orchestrator(context)
                .execute(&context.request, &context.source, "echo ok")
                .await
        })
        .expect_err("the scenario must fail")
}

#[rstest]
fn a_readiness_failure_runs_cleanup(volume_context: RunContextResult) {
    let context = volume_context.expect("the fixture should build");
    for _ in 0..64 {
        context.runner.push_front_exit_code(255);
    }

    let err = run(&context);

    // The primary readiness failure survives a verified cleanup unchanged.
    assert!(matches!(err, RunError::SshReadiness { .. }), "{err:?}");
    assert_eq!(
        context.backend.events(),
        vec!["destroy"],
        "the single top-level exit must run ownership-aware cleanup"
    );
    assert_eq!(context.backend.destroy_calls(), 1);
}

#[rstest]
fn a_failed_cleanup_reports_the_residue_beside_the_primary_failure(
    volume_context: RunContextResult,
) {
    let context = volume_context.expect("the fixture should build");
    context.backend.fail_on_detach();
    for _ in 0..64 {
        context.runner.push_front_exit_code(255);
    }

    let err = run(&context);

    let RunError::Cleanup { failure } = &err else {
        panic!("expected a cleanup failure, got {err:?}");
    };
    let RunCleanupFailure {
        primary,
        cleanup,
        cleanup_verified,
        ..
    } = failure.as_ref();
    assert!(
        matches!(primary.as_deref(), Some(RunError::SshReadiness { .. })),
        "the primary failure must be preserved: {primary:?}"
    );
    assert!(cleanup.is_some(), "the typed residue must be reported");
    assert!(!cleanup_verified);
    let rendered = err.to_string();
    assert!(rendered.contains("cleanup failed"), "{rendered}");
    assert!(rendered.contains("SSH readiness failed"), "{rendered}");
}

#[rstest]
fn a_mount_transport_failure_with_a_failed_cleanup_reports_the_residue(
    volume_context: RunContextResult,
) {
    let context = volume_context.expect("the fixture should build");
    context.backend.fail_on_detach();
    // The fixture queues the readiness probe; the mount then reports an SSH
    // transport failure, and the cache release that follows succeeds.
    context.runner.push_output(Some(255), "", "");
    context.runner.push_success();

    let err = run(&context);

    let RunError::Cleanup { failure } = &err else {
        panic!("expected a cleanup failure, got {err:?}");
    };
    assert!(
        matches!(
            failure.primary.as_deref(),
            Some(RunError::CacheMount { .. })
        ),
        "the mount transport failure must be preserved: {failure:?}"
    );
    assert!(
        context.backend.events().is_empty(),
        "a failed detach never reaches the destroy step: {:?}",
        context.backend.events()
    );
}
