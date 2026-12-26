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

#[scenario(
    path = "tests/features/run.feature",
    name = "Refuse a project-key run when the project has no SSH keys"
)]
fn scenario_run_refuses_empty_project_keys(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Check the project the run request targets for SSH keys"
)]
fn scenario_run_checks_requested_project_for_keys(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Refuse a project-key run when the key listing is forbidden"
)]
fn scenario_run_refuses_forbidden_key_listing(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Refuse a run before allocation when the identity file is missing"
)]
fn scenario_run_refuses_missing_identity(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Refuse an ephemeral run before allocation when key generation fails"
)]
fn scenario_run_refuses_key_generation_failure(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Refuse an ephemeral run when cloud-init user-data cannot be composed"
)]
fn scenario_run_refuses_user_data_composition(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "External SSH access skips the project-key query and proceeds"
)]
fn scenario_run_external_access(run_context_result: RunContextResult) { drop(run_context_result); }

#[scenario(
    path = "tests/features/run.feature",
    name = "Ephemeral SSH access installs the script alone and removes the key"
)]
fn scenario_run_ephemeral_script_alone(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Ephemeral SSH access composes cloud-config into multipart user-data"
)]
fn scenario_run_ephemeral_multipart(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Give actionable guidance when SSH authentication is refused"
)]
fn scenario_ssh_readiness_guidance(run_context_result: RunContextResult) {
    drop(run_context_result);
}

#[scenario(
    path = "tests/features/run.feature",
    name = "Classify a non-publickey SSH failure as a connection failure"
)]
fn scenario_ssh_readiness_connection_failure(run_context_result: RunContextResult) {
    drop(run_context_result);
}
