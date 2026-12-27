//! Signals that arrive during cleanup must not reclassify a finished step.
//!
//! The step failure is classified before teardown starts, so only a signal
//! already active when the step failed turns it into a cancellation.

use mriya::{CancelHandle, RunError, Signal, run::RunInputs};
use rstest::rstest;
use tokio::runtime::Runtime;

use super::{
    owned_execution::{ledger, orchestrator},
    test_helpers::{RunContextResult, run_context_result},
};

/// A signal arriving during cleanup must not turn an earlier step failure
/// into a cancellation.
#[rstest]
fn a_signal_during_cleanup_keeps_the_step_failure(run_context_result: RunContextResult) {
    let context = run_context_result.expect("the fixture should build");
    context.runner.push_failure(7);
    let (cancel_handle, cancellation) = CancelHandle::channel(mriya::sync::kill_active_children);
    context.backend.signal_during_cleanup(cancel_handle);
    let orchestrator = orchestrator(&context).expect("the orchestrator should build");
    let ledger = ledger(&context);
    let runtime = Runtime::new().expect("the async runtime should start");

    let error = runtime
        .block_on(orchestrator.execute_owned(RunInputs {
            request: &context.request,
            ledger: &ledger,
            source: (&context.source).into(),
            remote_command: "echo ok",
            cancellation: &cancellation,
            staged: false,
        }))
        .expect_err("the sync failure must fail the run");

    let RunError::Cleanup { failure } = error else {
        panic!("expected a cleanup failure preserving the step error, got {error:?}");
    };
    assert!(
        failure.cleanup_verified,
        "cleanup verified before the signal changed the outcome"
    );
    assert!(
        matches!(failure.primary.as_deref(), Some(RunError::Sync { .. })),
        "the step failure must stay primary: {:?}",
        failure.primary
    );
    assert_eq!(failure.signal, Some(Signal::Interrupt));
}
