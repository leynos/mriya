//! Cloud-init deadline and observer tests for the controlled orchestrator.
//!
//! These cases use a deadline-expiry observer to exercise the cloud-init wait
//! path when the run deadline expires mid-phase, and verify a pure
//! cloud-init budget expiry still reports a provisioning timeout.

use std::time::{Duration, Instant};

use anyhow::ensure;
use mriya::{
    CancelHandle,
    RunError,
    RunOrchestrator,
    bench::{
        observe::{Observation, RunObserver},
        record::PhaseKind,
    },
    run::RunInputs,
    run_control::{RunControl, StopReason},
    sync::Syncer,
};
use rstest::rstest;
use tokio::runtime::Runtime;

use super::{
    owned_execution::ledger,
    test_doubles::ScriptedBackendError,
    test_helpers::{RunContext, RunContextResult, run_context_result},
};

/// Observer that waits until the run's deadline passes as sync ends.
///
/// Arranging this gap deterministically exercises the path where cloud-init
/// sees an expired run deadline before its first probe.
struct DeadlineExpiryObserver {
    /// Shared run control carrying the deadline.
    control: RunControl,
}

impl RunObserver for DeadlineExpiryObserver {
    fn observe(&self, observation: Observation<'_>) {
        if let Observation::PhaseFinished {
            phase: PhaseKind::Sync,
            ..
        } = observation
            && let Some(deadline) = self.control.deadline()
        {
            while Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

/// Runs a controlled orchestrator with cloud-init configured and tuned timing.
struct CloudInitTiming {
    /// Delay between cloud-init probes.
    poll_interval: Duration,
    /// Maximum wait for cloud-init completion.
    wait_timeout: Duration,
}

fn run_controlled_cloud_init(
    context: &RunContext,
    control: RunControl,
    observer: Box<dyn RunObserver>,
    timing: &CloudInitTiming,
) -> Result<mriya::run::RunOutcome, RunError<ScriptedBackendError>> {
    let syncer = Syncer::new(context.sync_config.clone(), context.runner.clone())
        .expect("the syncer should build");
    let orchestrator = RunOrchestrator::new(context.backend.clone(), syncer)
        .with_run_control(control)
        .with_teardown_budget(Duration::from_secs(120))
        .with_cloud_init_poll_interval(timing.poll_interval)
        .with_cloud_init_wait_timeout(timing.wait_timeout)
        .with_observer(observer);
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

/// A run deadline that expires before the cloud-init loop reports the timeout
/// stop reason and exit status rather than a provisioning timeout.
#[rstest]
fn a_run_deadline_before_cloud_init_reports_the_run_timeout(
    run_context_result: RunContextResult,
) -> anyhow::Result<()> {
    let mut context = run_context_result?;
    context.request.cloud_init_user_data = Some(String::from("#cloud-config\n"));
    // The fixture already queued the readiness probe; this response is sync.
    context.runner.push_success();
    let control = RunControl::with_deadline(Instant::now() + Duration::from_secs(1));
    let observer = DeadlineExpiryObserver {
        control: control.clone(),
    };

    let Err(error) = run_controlled_cloud_init(
        &context,
        control,
        Box::new(observer),
        &CloudInitTiming {
            poll_interval: Duration::from_millis(1),
            wait_timeout: Duration::from_secs(60),
        },
    ) else {
        anyhow::bail!("an expired run deadline must fail the cloud-init wait");
    };

    ensure!(
        error.stop_reason() == Some(StopReason::TimedOut),
        "{error:?}"
    );
    ensure!(
        error.to_string().contains("cloud-init wait stopped"),
        "the stop must come from the cloud-init wait: {error}"
    );
    ensure!(
        context.runner.invocations().len() == 2,
        "no cloud-init probe may start after the run deadline: {:?}",
        context.runner.invocations()
    );
    ensure!(context.backend.destroy_calls() == 1);
    Ok(())
}

/// An expired cloud-init budget with no run stop still reports the
/// provisioning timeout rather than a stop reason.
#[rstest]
fn a_cloud_init_budget_expiry_reports_a_provisioning_timeout(
    run_context_result: RunContextResult,
) -> anyhow::Result<()> {
    let mut context = run_context_result?;
    context.request.cloud_init_user_data = Some(String::from("#cloud-config\n"));
    context.runner.push_success();
    for _ in 0..64 {
        context.runner.push_exit_code(1);
    }
    let control = RunControl::new();

    let Err(error) = run_controlled_cloud_init(
        &context,
        control,
        Box::new(mriya::bench::observe::NoopObserver),
        &CloudInitTiming {
            poll_interval: Duration::from_millis(1),
            wait_timeout: Duration::from_millis(20),
        },
    ) else {
        anyhow::bail!("a slow cloud-init must fail the wait");
    };

    ensure!(
        matches!(error, RunError::ProvisioningTimeout { .. }),
        "expected a provisioning timeout, got {error:?}"
    );
    ensure!(error.stop_reason().is_none(), "{error:?}");
    ensure!(context.backend.destroy_calls() == 1);
    Ok(())
}
