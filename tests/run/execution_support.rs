//! Orchestrator construction and execution for the run scenarios.
//!
//! Kept beside the steps so each file stays focused and within the module
//! budget.

use std::time::Duration;

use mriya::{
    CancelHandle,
    InstanceRequest,
    ResourceLedger,
    RunOrchestrator,
    Signal,
    sync::Syncer,
    test_support::ScriptedRunner,
};
use tokio::runtime::Runtime;

use super::{
    bdd_steps::StepError,
    test_doubles::{ScriptedBackend, ScriptedBackendError},
    test_helpers::RunTestError,
};

/// Cloud-init timing overrides gathered from a scenario.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct TimingOverrides {
    /// Readiness poll interval override.
    pub(super) poll_interval: Option<Duration>,
    /// Readiness wait timeout override.
    pub(super) wait_timeout: Option<Duration>,
}

/// Inputs for one scenario run.
#[derive(Clone, Copy)]
pub(super) struct RunExecutionInputs<'a> {
    /// The instance request to run.
    pub(super) request: &'a InstanceRequest,
    /// The workspace to synchronize.
    pub(super) source: &'a camino::Utf8Path,
    /// The run's ownership ledger.
    pub(super) ledger: &'a ResourceLedger,
    /// The remote command to execute.
    pub(super) command: &'a str,
    /// Whether the scenario cancels after the first allocation.
    pub(super) cancel_after_allocation: bool,
    /// The scripted backend, used to observe the allocation.
    pub(super) backend: &'a ScriptedBackend,
}

/// The result of one scenario run.
pub(super) type RunExecution =
    Result<mriya::sync::RemoteCommandOutput, mriya::RunError<ScriptedBackendError>>;

/// Builds the orchestrator for one scenario, applying timing overrides.
pub(super) fn build_orchestrator(
    backend: &ScriptedBackend,
    runner: &ScriptedRunner,
    sync_config: &mriya::sync::SyncConfig,
    timing: TimingOverrides,
) -> Result<RunOrchestrator<ScriptedBackend, ScriptedRunner>, StepError> {
    let TimingOverrides {
        poll_interval,
        wait_timeout,
    } = timing;
    let syncer = Syncer::new(sync_config.clone(), runner.clone())
        .map_err(RunTestError::from)
        .map_err(StepError::from)?;
    let mut orchestrator = RunOrchestrator::new(backend.clone(), syncer);
    if let Some(interval) = poll_interval {
        orchestrator = orchestrator.with_cloud_init_poll_interval(interval);
    }
    if let Some(timeout) = wait_timeout {
        orchestrator = orchestrator.with_cloud_init_wait_timeout(timeout);
    }
    Ok(orchestrator)
}

/// Executes one run, optionally cancelling it after its first allocation.
pub(super) fn execute_run(
    runtime: &Runtime,
    orchestrator: RunOrchestrator<ScriptedBackend, ScriptedRunner>,
    inputs: RunExecutionInputs<'_>,
) -> RunExecution {
    let RunExecutionInputs {
        request,
        source,
        ledger,
        command,
        cancel_after_allocation,
        backend,
    } = inputs;
    let (cancel, cancellation) = CancelHandle::channel(mriya::sync::kill_active_children);
    let recorder = backend.clone();
    runtime.block_on(async move {
        let execute = orchestrator.execute_owned(mriya::run::RunInputs {
            request,
            ledger,
            source: source.into(),
            remote_command: command,
            cancellation: &cancellation,
        });
        if !cancel_after_allocation {
            return execute.await.map(|outcome| outcome.output);
        }

        // The backend records its allocation and then pends, so the observer
        // resolves first. Bounding the whole interaction means a missed
        // interrupt fails the scenario instead of hanging it.
        let limit = Duration::from_secs(30);
        let interrupt_handle = cancel.clone();
        let interrupt = async move {
            recorder.wait_until_recorded().await;
            interrupt_handle.cancel(Signal::Interrupt);
        };
        tokio::pin!(execute);
        tokio::pin!(interrupt);
        tokio::time::timeout(limit, async {
            tokio::select! {
                result = &mut execute => result,
                () = &mut interrupt => execute.await,
            }
        })
        .await
        .expect("the cancellation scenario must settle within its bound")
        .map(|outcome| outcome.output)
    })
}
