//! Orchestrator entry points that own an externally supplied ledger.
//!
//! `execute_owned` composes the run outcome and cleans up on every exit, while
//! `execute_phases` hands the ledger back for a separately bounded teardown.
//! These cases drive both against the scripted backend and assert what the
//! provider saw and which notes reached the caller.

use anyhow::{Result, anyhow};
use mriya::{
    AllocationScope,
    CancelHandle,
    ResourceLedger,
    RunError,
    RunOrchestrator,
    run::RunInputs,
    sync::Syncer,
    test_support::ScriptedRunner,
};
use rstest::rstest;
use tokio::runtime::Runtime;

use super::{
    test_doubles::ScriptedBackend,
    test_helpers::{RunContext, RunContextResult, run_context_result},
};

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
