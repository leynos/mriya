//! BDD scenarios for the init workflow.
//!
//! These scenarios bind the init feature file to the init step definitions.
//! They exercise `mriya init` over scripted providers and environments,
//! checking reported results and configuration-store side effects.

use rstest_bdd_macros::scenario;

use super::test_helpers::{InitContextResult, init_context_result};

#[scenario(
    path = "tests/features/init.feature",
    name = "Prepare a cache volume and update configuration"
)]
fn scenario_prepare_volume(init_context_result: InitContextResult) { drop(init_context_result); }

#[scenario(
    path = "tests/features/init.feature",
    name = "Surface formatting failures and still clean up"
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
    name = "Surface provisioning failures"
)]
fn scenario_provision_failure(init_context_result: InitContextResult) { drop(init_context_result); }

#[scenario(
    path = "tests/features/init.feature",
    name = "Surface readiness failures and still clean up"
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
    name = "Surface SSH authentication failure when cleanup also fails"
)]
fn scenario_ssh_readiness_cleanup_failure(init_context_result: InitContextResult) {
    drop(init_context_result);
}

#[scenario(
    path = "tests/features/init.feature",
    name = "Surface cleanup failures and still report the volume"
)]
fn scenario_cleanup_failure(init_context_result: InitContextResult) { drop(init_context_result); }

#[scenario(
    path = "tests/features/init.feature",
    name = "Keep a formatted volume recoverable when the config write fails"
)]
fn scenario_config_write_failure(init_context_result: InitContextResult) {
    drop(init_context_result);
}

#[scenario(
    path = "tests/features/init.feature",
    name = "Surface detachment failures and still teardown"
)]
fn scenario_detach_failure(init_context_result: InitContextResult) { drop(init_context_result); }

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
