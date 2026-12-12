//! BDD scenarios for the run workflow.

use rstest_bdd_macros::scenario;

use super::test_helpers::{RunContextResult, run_context_result};

#[scenario(
    path = "tests/features/run.feature",
    name = "Propagate remote exit codes through the CLI orchestrator"
)]
fn scenario_propagate_exit_codes(run_context_result: RunContextResult) { drop(run_context_result); }

#[scenario(
    path = "tests/features/run.feature",
    name = "Surface sync failures and still teardown"
)]
fn scenario_surface_sync_failures(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Surface teardown failure after success"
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
    name = "Fail and tear down when the configured cache cannot be verified"
)]
fn scenario_volume_mount_failure_tears_down(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Unmount and detach the cache before destroying the VM"
)]
fn scenario_unmount_before_teardown(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Report an unverified unmount after teardown succeeds"
)]
fn scenario_report_unverified_unmount(run_context_result: RunContextResult) {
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
    name = "Surface cloud-init provisioning check failures and still teardown"
)]
fn scenario_cloud_init_failure(run_context_result: RunContextResult) { drop(run_context_result); }

#[scenario(
    path = "tests/features/run.feature",
    name = "Surface cloud-init provisioning timeout and still teardown"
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
    name = "Fail and tear down when cache directories cannot be created"
)]
fn scenario_cache_directory_failure_tears_down(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Fail when the directory failure is scripted after the exit code"
)]
fn scenario_cache_directory_failure_is_order_independent(run_context_result: RunContextResult) {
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
    name = "Surface SSH authentication failure at the readiness deadline"
)]
fn scenario_ssh_readiness_timeout(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Surface SSH authentication failure and a failed teardown"
)]
fn scenario_ssh_readiness_teardown_failure(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Surface a cache mount transport failure and tear down"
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
