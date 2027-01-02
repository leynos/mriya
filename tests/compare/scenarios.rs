//! BDD scenarios for the paired comparison.
//!
//! These scenarios bind the comparison feature file to the comparison step
//! definitions under `tests/compare/`. They exercise `mriya compare` on one
//! instance over scripted backends and runners, including failures, wrapper
//! outcomes and manifests.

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
    name = "Report a workload failure and a teardown failure together"
)]
fn scenario_combined_failure(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}

#[scenario(
    path = "tests/features/compare.feature",
    name = "Cancel before provisioning"
)]
fn scenario_cancel_before_provisioning(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}

#[scenario(
    path = "tests/features/compare.feature",
    name = "Cancel during preparation"
)]
fn scenario_cancel_during_preparation(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}

#[scenario(path = "tests/features/compare.feature", name = "Fail during creation")]
fn scenario_fail_creation(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}

#[scenario(
    path = "tests/features/compare.feature",
    name = "Fail during readiness"
)]
fn scenario_fail_readiness(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}

#[scenario(
    path = "tests/features/compare.feature",
    name = "Fail during an arm transfer"
)]
fn scenario_fail_transfer(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}

#[scenario(
    path = "tests/features/compare.feature",
    name = "Cancel between invocations"
)]
fn scenario_cancel_between(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}

#[scenario(
    path = "tests/features/compare.feature",
    name = "Expire before provisioning"
)]
fn scenario_expire_before_provisioning(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}

#[scenario(
    path = "tests/features/compare.feature",
    name = "Fail the deadline wrapper during an invocation"
)]
fn scenario_wrapper_failed(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}

#[scenario(
    path = "tests/features/compare.feature",
    name = "Expire the deadline wrapper during an invocation"
)]
fn scenario_wrapper_expired(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}

#[scenario(
    path = "tests/features/compare.feature",
    name = "Route build caches per arm"
)]
fn scenario_route_build_caches(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}

#[scenario(
    path = "tests/features/compare.feature",
    name = "Expire at the request expiry on the injected clock"
)]
fn scenario_expire_at_clock(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}

#[scenario(
    path = "tests/features/compare.feature",
    name = "Fail closed when the comparison clock cannot be read"
)]
fn scenario_unreadable_clock(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}

#[scenario(
    path = "tests/features/compare.feature",
    name = "Do not prepare arm targets when routing is disabled"
)]
fn scenario_no_arm_targets(compare_context_result: CompareContextResult) {
    drop(compare_context_result);
}
