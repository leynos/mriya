//! BDD scenarios for the init workflow.

use rstest_bdd_macros::scenario;

use super::test_helpers::{InitContextResult, init_context_result};

#[scenario(
    path = "tests/features/init.feature",
    name = "Prepare a cache volume and update configuration"
)]
fn scenario_prepare_volume(init_context_result: InitContextResult) { drop(init_context_result); }

#[scenario(
    path = "tests/features/init.feature",
    name = "Surface formatting failures and still teardown"
)]
fn scenario_format_failure(init_context_result: InitContextResult) { drop(init_context_result); }

#[scenario(
    path = "tests/features/init.feature",
    name = "Reject overwriting an existing volume ID without force"
)]
fn scenario_existing_volume_rejected(init_context_result: InitContextResult) {
    drop(init_context_result);
}

#[scenario(
    path = "tests/features/init.feature",
    name = "Allow overwriting an existing volume ID with force"
)]
fn scenario_existing_volume_forced(init_context_result: InitContextResult) {
    drop(init_context_result);
}

#[scenario(
    path = "tests/features/init.feature",
    name = "Never delete a volume that was already configured"
)]
fn scenario_existing_volume_never_deleted(init_context_result: InitContextResult) {
    drop(init_context_result);
}

#[scenario(
    path = "tests/features/init.feature",
    name = "Refuse to replace a volume ID the environment supplies"
)]
fn scenario_environment_volume_rejected(init_context_result: InitContextResult) {
    drop(init_context_result);
}

#[scenario(
    path = "tests/features/init.feature",
    name = "Refuse to replace a volume ID the environment and file both supply"
)]
fn scenario_environment_and_file_volume_rejected(init_context_result: InitContextResult) {
    drop(init_context_result);
}

#[scenario(
    path = "tests/features/init.feature",
    name = "Reject an impossible boot-volume request before allocating cache"
)]
fn scenario_preflight_failure(init_context_result: InitContextResult) { drop(init_context_result); }

#[scenario(
    path = "tests/features/init.feature",
    name = "Surface volume creation failures"
)]
fn scenario_volume_create_failure(init_context_result: InitContextResult) {
    drop(init_context_result);
}

#[scenario(
    path = "tests/features/init.feature",
    name = "Surface volume readiness failures and delete the owned volume"
)]
fn scenario_volume_ready_failure(init_context_result: InitContextResult) {
    drop(init_context_result);
}

#[scenario(
    path = "tests/features/init.feature",
    name = "Surface provisioning failures"
)]
fn scenario_provision_failure(init_context_result: InitContextResult) { drop(init_context_result); }

#[scenario(
    path = "tests/features/init.feature",
    name = "Retain the volume when provisioning cannot confirm detachment"
)]
fn scenario_retained_on_provision_failure(init_context_result: InitContextResult) {
    drop(init_context_result);
}

#[scenario(
    path = "tests/features/init.feature",
    name = "Surface readiness failures and still teardown"
)]
fn scenario_wait_failure(init_context_result: InitContextResult) { drop(init_context_result); }

#[scenario(
    path = "tests/features/init.feature",
    name = "Surface SSH authentication failure before formatting"
)]
fn scenario_ssh_readiness_failure(init_context_result: InitContextResult) {
    drop(init_context_result);
}

#[scenario(
    path = "tests/features/init.feature",
    name = "Surface SSH authentication failure when cache detachment also fails"
)]
fn scenario_ssh_readiness_detach_failure(init_context_result: InitContextResult) {
    drop(init_context_result);
}

#[scenario(
    path = "tests/features/init.feature",
    name = "Surface ordered-teardown failures after formatting"
)]
fn scenario_detach_failure(init_context_result: InitContextResult) { drop(init_context_result); }

#[scenario(
    path = "tests/features/init.feature",
    name = "Report the retained volume when rollback deletion fails"
)]
fn scenario_retained_volume(init_context_result: InitContextResult) { drop(init_context_result); }

#[scenario(
    path = "tests/features/init.feature",
    name = "Delete the detached volume when the formatter destroy fails"
)]
fn scenario_delete_after_destroy_failure(init_context_result: InitContextResult) {
    drop(init_context_result);
}

#[scenario(
    path = "tests/features/init.feature",
    name = "Report the retained volume when destroy and deletion both fail"
)]
fn scenario_retained_after_destroy_and_delete_failure(init_context_result: InitContextResult) {
    drop(init_context_result);
}

#[scenario(
    path = "tests/features/init.feature",
    name = "Surface teardown failures after success"
)]
fn scenario_teardown_failure(init_context_result: InitContextResult) { drop(init_context_result); }

#[scenario(
    path = "tests/features/init.feature",
    name = "Preserve the format failure when teardown also fails"
)]
fn scenario_format_and_teardown_failure(init_context_result: InitContextResult) {
    drop(init_context_result);
}

#[scenario(
    path = "tests/features/init.feature",
    name = "Retain the helper when formatting fails and detachment also fails"
)]
fn scenario_format_and_detach_failure(init_context_result: InitContextResult) {
    drop(init_context_result);
}
