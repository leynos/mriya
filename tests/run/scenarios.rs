//! BDD scenarios for the run workflow.
//!
//! These scenarios bind the feature file under `tests/features/` to the run
//! step definitions. They exercise `mriya run` end to end over scripted
//! backends and runners, including failures, cache handling and manifests.

use rstest_bdd_macros::scenario;

use super::test_helpers::{RunContextResult, run_context_result};

#[scenario(
    path = "tests/features/run.feature",
    name = "Propagate remote exit codes through the CLI orchestrator"
)]
fn scenario_propagate_exit_codes(run_context_result: RunContextResult) { drop(run_context_result); }

#[scenario(path = "tests/features/run.feature", name = "Cancel during readiness")]
fn scenario_cancel_during_readiness(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Surface sync failures and still clean up"
)]
fn scenario_surface_sync_failures(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Surface cleanup failure after success"
)]
fn scenario_surface_teardown_failures(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Mount cache volume before syncing when volume ID is configured"
)]
fn scenario_mount_cache_volume(run_context_result: RunContextResult) { drop(run_context_result); }

#[scenario(
    path = "tests/features/run.feature",
    name = "Continue execution when volume mount fails"
)]
fn scenario_volume_mount_failure_continues(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Route Cargo caches to the mounted cache volume"
)]
fn scenario_route_cargo_caches(run_context_result: RunContextResult) { drop(run_context_result); }

#[scenario(
    path = "tests/features/run.feature",
    name = "Allow disabling cache routing"
)]
fn scenario_disable_cache_routing(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Wait for cloud-init readiness before executing the remote command"
)]
fn scenario_cloud_init_wait(run_context_result: RunContextResult) { drop(run_context_result); }

#[scenario(
    path = "tests/features/run.feature",
    name = "Surface cloud-init provisioning check failures and still clean up"
)]
fn scenario_cloud_init_failure(run_context_result: RunContextResult) { drop(run_context_result); }

#[scenario(
    path = "tests/features/run.feature",
    name = "Surface cloud-init provisioning timeout and still clean up"
)]
fn scenario_cloud_init_timeout(run_context_result: RunContextResult) { drop(run_context_result); }

#[scenario(
    path = "tests/features/run.feature",
    name = "Create cache subdirectories after mounting the volume"
)]
fn scenario_create_cache_subdirectories(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Allow disabling cache directory creation"
)]
fn scenario_disable_cache_directory_creation(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Wait for authentication after the SSH port becomes reachable"
)]
fn scenario_authenticate_after_tcp(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Record provenance on a successful run"
)]
fn scenario_record_provenance_success(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Record a failed run in the manifest"
)]
fn scenario_record_provenance_failure(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Surface SSH authentication failure at the readiness deadline"
)]
fn scenario_ssh_readiness_timeout(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Surface SSH authentication failure and a failed cleanup"
)]
fn scenario_ssh_readiness_teardown_failure(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Surface a cache mount transport failure and clean up"
)]
fn scenario_cache_mount_transport_failure(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Surface a cache mount call without an exit status"
)]
fn scenario_cache_mount_missing_status(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Surface a cache mount that cannot start"
)]
fn scenario_cache_mount_spawn_failure(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Surface a backend readiness failure and still teardown"
)]
fn scenario_backend_readiness_failure(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Preserve the remote exit status when teardown fails"
)]
fn scenario_preserve_remote_status_on_teardown_failure(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Report a missing remote status when teardown fails"
)]
fn scenario_missing_remote_status_on_teardown_failure(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Retain the instance when a sync failure is followed by a failed detach"
)]
fn scenario_sync_failure_with_failed_detach(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Route Cargo caches for a sync workload"
)]
fn scenario_route_cargo_caches_for_sync(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Route Cargo caches for an umount workload"
)]
fn scenario_route_cargo_caches_for_umount(run_context_result: RunContextResult) {
    drop(run_context_result);
}
