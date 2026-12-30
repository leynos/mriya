//! Controlled-orchestrator stop behaviour and teardown budget.
//!
//! These cases drive `execute_owned` with an installed [`RunControl`] against
//! the scripted provider stub, proving a stop runs ownership-aware cleanup
//! exactly once, a stop during teardown keeps the first status, and the
//! separate teardown deadline is supplied to cleanup.

use std::{
    ffi::OsString,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::ensure;
use mriya::{
    CancelHandle,
    RunError,
    RunOrchestrator,
    run::RunInputs,
    run_control::{RunControl, StopReason},
    sync::{CommandOutput, CommandRunner, SyncError, Syncer},
    test_support::ScriptedRunner,
};
use rstest::rstest;
use tokio::runtime::Runtime;

use super::{
    owned_execution::ledger,
    test_doubles::ScriptedBackendError,
    test_helpers::{RunContext, RunContextResult, run_context_result},
};

/// Runner that records a stop at a chosen call and reports a killed child.
#[derive(Clone, Debug)]
pub(super) struct StopOnCallRunner {
    /// Scripted outcomes for calls before the stop.
    pub(super) inner: ScriptedRunner,
    /// Shared control that receives the stop.
    pub(super) control: RunControl,
    /// Stop reason to record.
    pub(super) reason: StopReason,
    /// Zero-based call index at which the stop is recorded.
    pub(super) stop_at: usize,
    /// Calls observed so far.
    pub(super) calls: Arc<AtomicUsize>,
}

impl CommandRunner for StopOnCallRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == self.stop_at {
            let _recorded = self.control.request_stop(self.reason);
            return Err(SyncError::Cancelled {
                program: program.to_owned(),
                reason: self.reason,
                stop_note: String::new(),
            });
        }
        self.inner.run(program, args)
    }
}

/// Runs the controlled orchestrator for `runner` and `control`.
pub(super) fn run_controlled(
    context: &RunContext,
    runner: impl CommandRunner + 'static,
    control: RunControl,
) -> Result<mriya::run::RunOutcome, RunError<ScriptedBackendError>> {
    let syncer = Syncer::new(context.sync_config.clone(), runner).expect("the syncer should build");
    let orchestrator = RunOrchestrator::new(context.backend.clone(), syncer)
        .with_run_control(control)
        .with_teardown_budget(Duration::from_secs(120));
    let (_, cancellation) = CancelHandle::channel(mriya::sync::kill_active_children);
    let ledger = ledger(context);
    Runtime::new()
        .expect("the async runtime should start")
        .block_on(orchestrator.execute_owned(RunInputs {
            request: &context.request,
            ledger: &ledger,
            source: (&context.source).into(),
            remote_command: "echo ok",
            cancellation: &cancellation,
        }))
}

/// Returns an instant a millisecond in the past.
fn past_deadline() -> Instant {
    Instant::now()
        .checked_sub(Duration::from_millis(1))
        .expect("the instant stays representable")
}

/// A stop during sync or workload cleans up once with the teardown budget.
#[rstest]
#[case::sync(StopReason::Interrupted, 1, 130)]
#[case::workload(StopReason::Terminated, 2, 143)]
fn a_stop_during_a_phase_cleans_up_once(
    run_context_result: RunContextResult,
    #[case] reason: StopReason,
    #[case] stop_at: usize,
    #[case] expected_status: i32,
) -> anyhow::Result<()> {
    let context = run_context_result?;
    context.runner.push_success();
    if stop_at > 1 {
        context.runner.push_success();
    }
    let control = RunControl::new();
    let runner = StopOnCallRunner {
        inner: context.runner.clone(),
        control: control.clone(),
        reason,
        stop_at,
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let before = Instant::now();

    let Err(error) = run_controlled(&context, runner, control.clone()) else {
        anyhow::bail!("a stopped phase must not complete the run");
    };

    ensure!(error.stop_reason() == Some(reason), "{error:?}");
    ensure!(mriya::exit_status::stop_exit_status(reason) == expected_status);
    ensure!(
        context.backend.destroy_calls() == 1,
        "cleanup must destroy the instance exactly once"
    );
    ensure!(context.backend.successful_destroy_calls() == 1);
    ensure!(context.backend.destroyed_ids() == vec![String::from("scripted-id")]);
    let deadlines = context.backend.cleanup_deadlines();
    ensure!(deadlines.len() == 1, "teardown must run once");
    let deadline = deadlines
        .first()
        .copied()
        .flatten()
        .ok_or_else(|| anyhow::anyhow!("the teardown budget must supply a deadline"))?;
    let earliest = before + Duration::from_secs(120);
    ensure!(
        deadline >= earliest && deadline <= Instant::now() + Duration::from_secs(120),
        "teardown deadline {deadline:?} is outside its 120-second budget"
    );
    Ok(())
}

/// A stop during cleanup retains the first status and reports the wrapper.
#[rstest]
fn a_stop_during_teardown_retains_the_first_status(
    run_context_result: RunContextResult,
) -> anyhow::Result<()> {
    let context = run_context_result?;
    context.runner.push_success();
    context.runner.push_success();
    context.runner.push_exit_code(0);
    let control = RunControl::new();
    context
        .backend
        .stop_during_cleanup(control.clone(), StopReason::Terminated);

    let Err(error) = run_controlled(&context, context.runner.clone(), control) else {
        anyhow::bail!("a stop during teardown must be reported");
    };

    ensure!(error.stop_reason() == Some(StopReason::Terminated));
    let RunError::Cleanup { failure } = error else {
        anyhow::bail!("expected a cleanup wrapper, got {error:?}");
    };
    ensure!(failure.cleanup_verified, "{failure:?}");
    ensure!(
        matches!(
            failure.primary.as_deref(),
            Some(RunError::Stopped {
                reason: StopReason::Terminated,
                ..
            })
        ),
        "{:?}",
        failure.primary
    );
    ensure!(
        failure.output.as_ref().and_then(|output| output.exit_code) == Some(0),
        "the completed workload status must be preserved"
    );
    ensure!(context.backend.destroy_calls() == 1);
    Ok(())
}

/// An expired deadline before allocation stops without provider calls.
#[rstest]
fn a_deadline_before_allocation_makes_no_provider_calls(
    run_context_result: RunContextResult,
) -> anyhow::Result<()> {
    let context = run_context_result?;
    let control = RunControl::with_deadline(past_deadline());

    let Err(error) = run_controlled(&context, context.runner.clone(), control) else {
        anyhow::bail!("an expired deadline must stop the run");
    };

    ensure!(error.stop_reason() == Some(StopReason::TimedOut));
    ensure!(context.backend.destroy_calls() == 0);
    ensure!(context.backend.cleanup_deadlines() == Vec::<Option<Instant>>::new());
    ensure!(
        context.runner.invocations().is_empty(),
        "no local child may start after the deadline"
    );
    Ok(())
}

/// A controlled readiness stop reports the stop reason and still cleans up.
#[rstest]
fn a_stopped_backend_readiness_reports_the_stop_and_cleans_up(
    run_context_result: RunContextResult,
) -> anyhow::Result<()> {
    let context = run_context_result?;
    context.backend.stop_on_wait();
    let control = RunControl::new();

    let Err(error) = run_controlled(&context, context.runner.clone(), control) else {
        anyhow::bail!("a stopped readiness wait must not complete the run");
    };

    ensure!(
        error.stop_reason() == Some(StopReason::Terminated),
        "{error:?}"
    );
    ensure!(
        error
            .to_string()
            .contains("readiness wait stopped because the run was terminated by SIGTERM"),
        "the diagnostic must name the readiness stop: {error}"
    );
    ensure!(context.backend.destroy_calls() == 1);
    ensure!(context.runner.invocations().is_empty());
    Ok(())
}

/// A stop that arrives during teardown after a work failure decides the exit
/// status while the earlier failure remains visible as a warning.
#[rstest]
#[case::sigint(StopReason::Interrupted, 130)]
#[case::sigterm(StopReason::Terminated, 143)]
fn a_stop_during_teardown_after_a_work_failure_keeps_the_stop_status(
    run_context_result: RunContextResult,
    #[case] reason: StopReason,
    #[case] expected: i32,
) -> anyhow::Result<()> {
    let context = run_context_result?;
    // The fixture queued the readiness probe; this failure is the workspace
    // sync attempt, which fails before teardown starts.
    context.runner.push_failure(7);
    let control = RunControl::new();
    context.backend.stop_during_cleanup(control.clone(), reason);

    let Err(error) = run_controlled(&context, context.runner.clone(), control) else {
        anyhow::bail!("a stopped teardown after a work failure must not complete");
    };

    ensure!(error.stop_reason() == Some(reason), "{error:?}");
    ensure!(mriya::exit_status::stop_exit_status(reason) == expected);
    ensure!(
        error.to_string().contains("simulated failure")
            || error.to_string().contains("workspace sync failed"),
        "the earlier work failure must stay visible: {error}"
    );
    ensure!(context.backend.destroy_calls() == 1);
    Ok(())
}

/// A stop that arrives during teardown after an allocation failure decides
/// the exit status while the allocation diagnostic stays visible.
#[rstest]
#[case::sigint(StopReason::Interrupted, 130)]
#[case::sigterm(StopReason::Terminated, 143)]
fn a_stop_during_teardown_after_an_allocation_failure_keeps_the_stop_status(
    run_context_result: RunContextResult,
    #[case] reason: StopReason,
    #[case] expected: i32,
) -> anyhow::Result<()> {
    let context = run_context_result?;
    context.backend.fail_on_create();
    let control = RunControl::new();
    context.backend.stop_during_cleanup(control.clone(), reason);

    let Err(error) = run_controlled(&context, context.runner.clone(), control) else {
        anyhow::bail!("a stopped teardown after an allocation failure must not complete");
    };

    ensure!(error.stop_reason() == Some(reason), "{error:?}");
    ensure!(mriya::exit_status::stop_exit_status(reason) == expected);
    ensure!(
        error.to_string().contains("failed to create instance"),
        "the allocation diagnostic must stay visible: {error}"
    );
    ensure!(
        context.runner.invocations().is_empty(),
        "no local child may start after a failed allocation"
    );
    Ok(())
}
