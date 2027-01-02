//! Transport classification at the run orchestrator's workload boundary.
//!
//! A workload whose SSH transport fails is reported as a transport error
//! rather than an ordinary remote failure, so the CLI maps it to status 255
//! while teardown still runs.

use mriya::{CancelHandle, RunError, RunOrchestrator, run::RunInputs, sync::Syncer};
use rstest::rstest;
use tokio::runtime::Runtime;

use super::test_helpers::{RunContext, RunContextResult, run_context_result};

/// An SSH transport failure during the workload is classified as a transport
/// error rather than an ordinary remote command failure, so the CLI exits 255.
#[rstest]
fn a_workload_transport_failure_is_classified_as_transport(run_context_result: RunContextResult) {
    let context = run_context_result.expect("the fixture should build");
    context.runner.push_success();
    context
        .runner
        .push_raw_output(Some(255), "", "connection closed");
    let orchestrator = build_orchestrator(&context);
    let ledger = super::owned_execution::ledger(&context);
    let (_cancel, cancellation) = CancelHandle::channel(mriya::sync::kill_active_children);
    let runtime = Runtime::new().expect("the async runtime should start");

    let error = runtime
        .block_on(orchestrator.execute_owned(RunInputs {
            request: &context.request,
            ledger: &ledger,
            source: (&context.source).into(),
            remote_command: "echo ok",
            cancellation: &cancellation,
        }))
        .expect_err("a transport failure does not complete the run");

    assert!(
        matches!(error, RunError::Transport { .. }),
        "expected a transport failure, got {error:?}"
    );
    assert!(
        error.is_transport(),
        "the error must report transport: {error:?}"
    );
    assert!(
        error.to_string().contains("status 255"),
        "the diagnostic must name the SSH status: {error}"
    );
    assert!(
        context.backend.destroy_calls() > 0,
        "the server must be torn down after a transport failure"
    );
}

/// Builds the orchestrator for the scripted doubles.
fn build_orchestrator(
    context: &RunContext,
) -> RunOrchestrator<super::test_doubles::ScriptedBackend, mriya::test_support::ScriptedRunner> {
    let syncer = Syncer::new(context.sync_config.clone(), context.runner.clone())
        .expect("the syncer should build from the fixture configuration");
    RunOrchestrator::new(context.backend.clone(), syncer)
}
