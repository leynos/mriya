//! Cleanup after a failure preserves a configured cache volume.
//!
//! Deleting an instance can delete an attached volume, so ownership-aware
//! cleanup detaches every retained volume first. When cleanup cannot verify
//! that, the run reports the residue instead of claiming the instance is gone.

use std::time::Duration;

use mriya::{
    AccessReadiness,
    RunCleanupFailure,
    RunError,
    RunOrchestrator,
    run_control::{RunControl, StopReason},
    sync::{SyncError, Syncer},
};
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
    assert_eq!(
        context.backend.events(),
        vec!["detach_volume"],
        "a failed detach never reaches the destroy step"
    );
}

/// Runs one orchestrator call with an installed stop and scripted backend.
fn run_with_control(
    context: &RunContext,
    runner: impl mriya::sync::CommandRunner + 'static,
    control: RunControl,
    backend: &super::test_doubles::ScriptedBackend,
) -> mriya::RunError<super::test_doubles::ScriptedBackendError> {
    let syncer = Syncer::new(context.sync_config.clone(), runner)
        .expect("the sync configuration should validate");
    let orchestrator = RunOrchestrator::new(backend.clone(), syncer)
        .with_ssh_readiness_policy(AccessReadiness::new(Duration::from_millis(20)))
        .with_run_control(control)
        .with_teardown_budget(Duration::from_secs(120));
    let runtime = tokio::runtime::Runtime::new().expect("the async runtime should start");
    runtime
        .block_on(async {
            orchestrator
                .execute(&context.request, &context.source, "echo ok")
                .await
        })
        .expect_err("the scenario must fail")
}

/// A stop recorded when the cache mount transport fails decides the exit
/// status while the transport diagnostic stays in the message.
#[rstest]
#[case::sigint(StopReason::Interrupted, 130)]
#[case::sigterm(StopReason::Terminated, 143)]
fn a_mount_transport_failure_after_a_stop_keeps_the_stop_status(
    volume_context: RunContextResult,
    #[case] reason: StopReason,
    #[case] expected: i32,
) {
    let context = volume_context.expect("the fixture should build");
    let control = RunControl::new();
    // The fixture queued the readiness probe; the next call is the cache
    // mount, which reports SSH's transport status.
    context
        .runner
        .push_raw_output(Some(255), "", "transport failed");
    let stop_control = control.clone();
    let runner = StopAfterSecondCallRunner {
        inner: context.runner.clone(),
        control: stop_control,
        reason,
        calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    };
    let error = run_with_control(&context, runner, control, &context.backend);

    assert_eq!(
        error.stop_reason(),
        Some(reason),
        "the stop status must win over the mount transport failure: {error:?}"
    );
    assert_eq!(
        error
            .stop_reason()
            .map(mriya::exit_status::stop_exit_status),
        Some(expected),
        "the stop must decide the exit status"
    );
    assert!(
        error.to_string().contains("SSH failed while mounting"),
        "the transport diagnostic must stay in the message: {error}"
    );
}

/// Runner wrapper that records `reason` on its control on the second call.
#[derive(Clone, Debug)]
struct StopAfterSecondCallRunner {
    /// Scripted runner supplying the outcomes.
    inner: mriya::test_support::ScriptedRunner,
    /// Shared run control that receives the stop.
    control: RunControl,
    /// Stop reason recorded on the second call.
    reason: StopReason,
    /// Calls observed so far.
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl mriya::sync::CommandRunner for StopAfterSecondCallRunner {
    fn run(
        &self,
        program: &str,
        args: &[std::ffi::OsString],
    ) -> Result<mriya::sync::CommandOutput, SyncError> {
        let index = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let result = mriya::sync::CommandRunner::run(&self.inner, program, args);
        if index == 1 {
            let _recorded = self.control.request_stop(self.reason);
        }
        result
    }

    fn run_until(
        &self,
        program: &str,
        args: &[std::ffi::OsString],
        deadline: std::time::Instant,
    ) -> Result<mriya::sync::CommandOutput, SyncError> {
        let index = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let result = mriya::sync::CommandRunner::run_until(&self.inner, program, args, deadline);
        if index == 1 {
            let _recorded = self.control.request_stop(self.reason);
        }
        result
    }

    fn run_until_tracked(
        &self,
        call: &mriya::sync::TrackedCommand<'_>,
        control: &RunControl,
    ) -> Result<mriya::sync::CommandOutput, SyncError> {
        let index = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let result = mriya::sync::CommandRunner::run_until(
            &self.inner,
            call.program,
            call.args,
            call.deadline,
        );
        let _ = control;
        if index == 1 {
            let _recorded = self.control.request_stop(self.reason);
        }
        result
    }
}
