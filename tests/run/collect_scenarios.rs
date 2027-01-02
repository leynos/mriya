//! BDD scenarios for artefact collection ordering and failure isolation.

use rstest_bdd_macros::scenario;

use super::test_helpers::{RunContextResult, run_context_result};

#[scenario(
    path = "tests/features/collect.feature",
    name = "Collect artefacts before teardown when the workload exits non-zero"
)]
fn scenario_collect_after_non_zero_exit(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/collect.feature",
    name = "Collect artefacts after the workload runner fails"
)]
fn scenario_collect_after_runner_error(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/collect.feature",
    name = "Keep the workload status when artefact collection fails"
)]
fn scenario_collect_failure_keeps_status(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/collect.feature",
    name = "Do not collect artefacts when workspace sync fails"
)]
fn scenario_no_collect_on_sync_failure(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/collect.feature",
    name = "Report an empty collection before teardown when no paths are declared"
)]
fn scenario_empty_collection(run_context_result: RunContextResult) { drop(run_context_result); }

#[scenario(
    path = "tests/features/collect.feature",
    name = "Leave the invocation sequence unchanged when collection is not configured"
)]
fn scenario_unconfigured_collection(run_context_result: RunContextResult) {
    drop(run_context_result);
}
