//! Orchestrator entry points that own an externally supplied ledger.
//!
//! `execute_owned` composes the run outcome and cleans up on every exit, while
//! `execute_phases` hands the ledger back for a separately bounded teardown.
//! These cases drive both against the scripted backend and assert what the
//! provider saw and which notes reached the caller.

use std::{
    ffi::OsString,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use anyhow::{Result, anyhow};
use mriya::{
    AllocationScope,
    Backend,
    CancelHandle,
    ResourceLedger,
    ResourceRef,
    RunError,
    RunOrchestrator,
    Signal,
    run::RunInputs,
    sync::{CommandOutput, CommandRunner, SyncError, Syncer},
    test_support::ScriptedRunner,
};
use rstest::rstest;
use tokio::runtime::Runtime;

use super::{
    test_doubles::ScriptedBackend,
    test_helpers::{RunContext, RunContextResult, run_context_result},
};

/// Runner that cancels the run as the workspace sync starts.
///
/// The fixture queues the authenticated readiness probe before each
/// scenario's own remote work, so the second call is the rsync. Cancelling
/// before delegating models a signal that kills the sync child, and the
/// scripted response is the failure the killed process reports.
#[derive(Clone, Debug)]
struct SignalKilledSyncRunner {
    /// Scripted outcomes the fixture supplies.
    inner: ScriptedRunner,
    /// Cancellation handle the sync call pulls.
    cancel: CancelHandle,
    /// Number of runner calls observed so far.
    calls: Arc<AtomicUsize>,
}

impl CommandRunner for SignalKilledSyncRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 1 {
            self.cancel.cancel(Signal::Interrupt);
        }
        self.inner.run(program, args)
    }
}

/// A sync failure caused by an arriving signal is reported as a cancellation,
/// so the process exits with the signal status rather than 1.
#[rstest]
fn a_signal_killed_sync_is_reported_as_cancelled(run_context_result: RunContextResult) {
    let context = run_context_result.expect("the fixture should build");
    // The readiness probe is already queued; this response is the rsync and
    // models a process killed before it could report a status.
    context.runner.push_missing_exit_code();
    let (cancel, cancellation) = CancelHandle::channel();
    let runner = SignalKilledSyncRunner {
        inner: context.runner.clone(),
        cancel,
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let syncer = Syncer::new(context.sync_config.clone(), runner)
        .expect("the signal-aware syncer should build");
    let orchestrator = RunOrchestrator::new(context.backend.clone(), syncer);
    let ledger = ledger(&context);
    let runtime = Runtime::new().expect("the async runtime should start");

    let error = runtime
        .block_on(orchestrator.execute_owned(RunInputs {
            request: &context.request,
            ledger: &ledger,
            source: &context.source,
            remote_command: "echo ok",
            cancellation: &cancellation,
        }))
        .expect_err("a killed sync does not complete the run");

    let RunError::Cancelled(cancelled) = error else {
        panic!("expected a cancellation, got {error:?}");
    };
    assert_eq!(cancelled.signal, Signal::Interrupt);
    assert_eq!(cancelled.signal.exit_code(), 130);
    assert!(
        cancelled.cleanup.is_none(),
        "cleanup verified, so the cancellation must not carry a failure"
    );
    assert!(
        cancelled
            .warnings
            .iter()
            .any(|warning| warning.contains("workspace sync failed")),
        "the killed sync must still be reported: {:?}",
        cancelled.warnings
    );
}

/// Builds the orchestrator for the context's scripted doubles.
fn orchestrator(context: &RunContext) -> Result<RunOrchestrator<ScriptedBackend, ScriptedRunner>> {
    let syncer = Syncer::new(context.sync_config.clone(), context.runner.clone())
        .map_err(|error| anyhow!("{error}"))?;
    Ok(RunOrchestrator::new(context.backend.clone(), syncer))
}

/// Builds an in-memory ledger scoped to the fixture request.
fn ledger(context: &RunContext) -> ResourceLedger {
    ResourceLedger::in_memory(AllocationScope::new(
        context.request.zone.clone(),
        context.request.project_id.clone(),
    ))
}

#[rstest]
fn execute_owned_returns_the_remote_output_and_cleans_up(run_context_result: RunContextResult) {
    let context = run_context_result.expect("the fixture should build");
    context.runner.push_success();
    context.runner.push_exit_code(0);
    let orchestrator = orchestrator(&context).expect("the orchestrator should build");
    let ledger = ledger(&context);
    let (_cancel, cancellation) = CancelHandle::channel();
    let runtime = Runtime::new().expect("the async runtime should start");

    let outcome = runtime
        .block_on(orchestrator.execute_owned(RunInputs {
            request: &context.request,
            ledger: &ledger,
            source: &context.source,
            remote_command: "echo ok",
            cancellation: &cancellation,
        }))
        .expect("the run succeeds");

    assert_eq!(outcome.output.exit_code, Some(0));
    assert_eq!(context.backend.events(), vec!["destroy"]);
}

/// The scripted cleanup refuses a ledger with no recorded allocation.
#[rstest]
fn the_scripted_cleanup_requires_a_recorded_server(run_context_result: RunContextResult) {
    let context = run_context_result.expect("the fixture should build");
    let ledger = ledger(&context);
    let runtime = Runtime::new().expect("the async runtime should start");

    let failure = runtime
        .block_on(context.backend.cleanup(&ledger))
        .expect_err("an empty ledger cannot prove what cleanup may delete");

    assert!(
        failure
            .to_string()
            .contains("no server in the run's ledger"),
        "{failure}"
    );
}

/// The scripted cleanup reports the ledger's entries rather than inventing a
/// removal.
#[rstest]
fn the_scripted_cleanup_reports_the_ledger_entries(run_context_result: RunContextResult) {
    let context = run_context_result.expect("the fixture should build");
    let ledger = ledger(&context);
    let runtime = Runtime::new().expect("the async runtime should start");
    runtime
        .block_on(context.backend.create(&context.request, &ledger))
        .expect("the create records its allocation");

    let report = runtime
        .block_on(context.backend.cleanup(&ledger))
        .expect("cleanup finds the recorded allocation");

    assert_eq!(
        report.removed,
        vec![ResourceRef::server("scripted-id", "test-zone")]
    );
    assert!(report.preserved.is_empty(), "{:?}", report.preserved);
}

#[rstest]
fn execute_phases_returns_the_ledger_and_teardown_cleans_up(run_context_result: RunContextResult) {
    let context = run_context_result.expect("the fixture should build");
    context.runner.push_success();
    context.runner.push_exit_code(0);
    let orchestrator = orchestrator(&context).expect("the orchestrator should build");
    let runtime = Runtime::new().expect("the async runtime should start");

    let (handle, phases_ledger, observed) = runtime
        .block_on(orchestrator.execute_phases(&context.request, &context.source, "echo ok"))
        .expect("the phases complete");

    assert_eq!(observed.output.exit_code, Some(0));
    assert!(
        context.backend.events().is_empty(),
        "execute_phases must not tear the instance down"
    );

    runtime
        .block_on(orchestrator.teardown_observed(handle, &phases_ledger))
        .expect("teardown verifies cleanup");

    assert_eq!(context.backend.events(), vec!["destroy"]);
}

#[rstest]
fn execute_phases_cleans_up_a_failed_step(run_context_result: RunContextResult) {
    let context = run_context_result.expect("the fixture should build");
    context.runner.push_failure(7);
    let orchestrator = orchestrator(&context).expect("the orchestrator should build");
    let runtime = Runtime::new().expect("the async runtime should start");

    let error = runtime
        .block_on(orchestrator.execute_phases(&context.request, &context.source, "echo ok"))
        .expect_err("a sync failure fails the phases");

    assert!(matches!(error, RunError::Sync { .. }), "{error:?}");
    assert_eq!(context.backend.events(), vec!["destroy"]);
}

#[rstest]
fn execute_owned_keeps_the_journal_when_the_outcome_is_unknown(
    run_context_result: RunContextResult,
) {
    let context = run_context_result.expect("the fixture should build");
    context.runner.push_success();
    context.runner.push_exit_code(0);
    let orchestrator = orchestrator(&context).expect("the orchestrator should build");
    let ledger = ledger(&context);
    ledger.mark_outcome_unknown();
    let (_cancel, cancellation) = CancelHandle::channel();
    let runtime = Runtime::new().expect("the async runtime should start");

    let outcome = runtime
        .block_on(orchestrator.execute_owned(RunInputs {
            request: &context.request,
            ledger: &ledger,
            source: &context.source,
            remote_command: "echo ok",
            cancellation: &cancellation,
        }))
        .expect("the run succeeds");

    assert!(
        outcome
            .warnings
            .iter()
            .any(|warning| warning.contains("kept the recovery journal")),
        "{:?}",
        outcome.warnings
    );
}

#[rstest]
fn teardown_observed_reports_a_cleanup_failure(run_context_result: RunContextResult) {
    let context = run_context_result.expect("the fixture should build");
    context.runner.push_success();
    context.runner.push_exit_code(0);
    let orchestrator = orchestrator(&context).expect("the orchestrator should build");
    let runtime = Runtime::new().expect("the async runtime should start");
    let (handle, phases_ledger, _observed) = runtime
        .block_on(orchestrator.execute_phases(&context.request, &context.source, "echo ok"))
        .expect("the phases complete");

    context.backend.fail_on_detach();
    let error = runtime
        .block_on(orchestrator.teardown_observed(handle, &phases_ledger))
        .expect_err("an unverifiable cleanup is an error");

    let RunError::Teardown {
        completed, source, ..
    } = &error
    else {
        panic!("expected a teardown failure, got {error:?}");
    };
    assert!(
        completed.is_none(),
        "the split lifecycle has no completed workload"
    );
    let rendered = source.to_string();
    assert!(rendered.contains("cache detach failed"), "{rendered}");
}
