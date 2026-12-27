//! Teardown reporting for the ownership-ledger entry points.

use mriya::RunError;
use rstest::rstest;
use tokio::runtime::Runtime;

use super::{
    owned_execution::orchestrator,
    test_helpers::{RunContextResult, run_context_result},
};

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
