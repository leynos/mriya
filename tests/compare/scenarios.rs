//! BDD scenarios for the paired comparison.

use rstest_bdd_macros::scenario;

use super::test_helpers::{CompareContextResult, compare_context_result};

#[scenario(
    path = "tests/features/compare.feature",
    name = "Run five alternating pairs on one instance"
)]
fn scenario_five_pairs(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}

#[scenario(
    path = "tests/features/compare.feature",
    name = "Stop on the first failing invocation"
)]
fn scenario_stop_on_failure(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}

#[scenario(
    path = "tests/features/compare.feature",
    name = "Report a teardown failure"
)]
fn scenario_teardown_failure(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}

#[scenario(
    path = "tests/features/compare.feature",
    name = "Expire before provisioning"
)]
fn scenario_expire_before_provisioning(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}
