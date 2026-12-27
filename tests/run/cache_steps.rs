//! BDD step definitions for cache routing and cache directory management.

use mriya::sync::CACHE_SUBDIRECTORIES;
use rstest_bdd_macros::{given, then};

use super::{
    bdd_steps::{StepError, context},
    invocation_steps::{InvocationRole, classify_invocation, last_arg},
    test_helpers::{RunContext, RunContextResult},
};

/// Returns the remote payload of the last SSH invocation classified as the
/// requested workload.
///
/// The shared classifier identifies the probe, mount, cloud-init poll and
/// cache release by their own structure before matching the requested command,
/// so a workload named `sync` or `umount` cannot be confused with the cache
/// release payload that also contains those words.
fn last_ssh_remote_command(run_context: &RunContext) -> Result<String, StepError> {
    let Some(requested) = run_context.requested_command.as_deref() else {
        return Err(StepError::Assertion(String::from(
            "the scenario never requested a remote command",
        )));
    };
    let ssh_bin = run_context.sync_config.ssh_bin.as_str();
    run_context
        .runner
        .invocations()
        .into_iter()
        .rev()
        .filter(|invocation| {
            classify_invocation(invocation, ssh_bin, requested) == InvocationRole::RemoteCommand
        })
        .find_map(|invocation| last_arg(&invocation))
        .ok_or_else(|| {
            StepError::Assertion(format!(
                "missing ssh invocation for the requested command {requested:?}"
            ))
        })
}

#[given("cache routing is disabled")]
fn cache_routing_disabled(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let mut run_context = run_context_result?;
    run_context.sync_config.route_build_caches = false;
    Ok(Ok(run_context))
}

#[given("cache directory creation is disabled")]
fn cache_directory_creation_disabled(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let mut run_context = run_context_result?;
    run_context.sync_config.create_cache_directories = false;
    Ok(Ok(run_context))
}

#[then("the remote command routes Cargo caches to the volume")]
fn remote_command_routes_cargo_caches(
    run_context_result: &RunContextResult,
) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let remote_command = last_ssh_remote_command(run_context)?;
    for required in [
        "if mountpoint -q /mriya 2>/dev/null; then",
        "export CARGO_HOME=/mriya/cargo",
        "export RUSTUP_HOME=/mriya/rustup",
        "export CARGO_TARGET_DIR=/mriya/target",
        "export GOMODCACHE=/mriya/go/pkg/mod",
        "export GOCACHE=/mriya/go/build-cache",
        "export PIP_CACHE_DIR=/mriya/pip/cache",
        "export npm_config_cache=/mriya/npm/cache",
        "export YARN_CACHE_FOLDER=/mriya/yarn/cache",
        "export PNPM_STORE_PATH=/mriya/pnpm/store",
        "fi; cd",
    ] {
        if !remote_command.contains(required) {
            return Err(StepError::Assertion(format!(
                "expected remote command to include '{required}', got: {remote_command}"
            )));
        }
    }
    Ok(())
}

#[then("the remote command does not route Cargo caches")]
fn remote_command_does_not_route_cargo_caches(
    run_context_result: &RunContextResult,
) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let remote_command = last_ssh_remote_command(run_context)?;

    const CARGO_CACHE_VARS: &[&str] = &["CARGO_TARGET_DIR=", "CARGO_HOME=", "RUSTUP_HOME="];

    if CARGO_CACHE_VARS
        .iter()
        .any(|var| remote_command.contains(var))
    {
        return Err(StepError::Assertion(format!(
            "expected remote command to avoid cache routing, got: {remote_command}"
        )));
    }
    Ok(())
}

/// Finds the first SSH command classified as `role`.
///
/// Classification uses the shared structural classifier, so a requested
/// workload that happens to mention a mount path cannot be mistaken for the
/// mount command.
fn ssh_command_for_role(
    run_context: &RunContext,
    role: InvocationRole,
) -> Result<String, StepError> {
    let Some(requested) = run_context.requested_command.as_deref() else {
        return Err(StepError::Assertion(String::from(
            "the scenario never requested a remote command",
        )));
    };
    let ssh_bin = run_context.sync_config.ssh_bin.as_str();
    run_context
        .runner
        .invocations()
        .into_iter()
        .filter(|invocation| invocation.program == ssh_bin)
        .filter(|invocation| classify_invocation(invocation, ssh_bin, requested) == role)
        .find_map(|invocation| last_arg(&invocation))
        .ok_or_else(|| StepError::Assertion(format!("missing ssh command with role {role:?}")))
}

fn mount_ssh_command(run_context: &RunContext) -> Result<String, StepError> {
    ssh_command_for_role(run_context, InvocationRole::Mount)
}

#[then("the mount command creates cache subdirectories")]
fn mount_command_creates_cache_subdirectories(
    run_context_result: &RunContextResult,
) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let mount_command = mount_ssh_command(run_context)?;

    // Verify the mkdir -p command is present
    if !mount_command.contains("mkdir -p") {
        return Err(StepError::Assertion(format!(
            "expected mount command to include 'mkdir -p', got: {mount_command}"
        )));
    }

    // Verify all cache subdirectories are present using the production constant
    for subdir in CACHE_SUBDIRECTORIES {
        let expected = format!("/mriya/{subdir}");
        if !mount_command.contains(&expected) {
            return Err(StepError::Assertion(format!(
                "expected mount command to include '{expected}', got: {mount_command}"
            )));
        }
    }

    // Verify the mkdir is gated by a mountpoint check
    if !mount_command.contains("if mountpoint -q /mriya") {
        return Err(StepError::Assertion(format!(
            "expected mkdir to be gated by mountpoint check, got: {mount_command}"
        )));
    }

    Ok(())
}

#[then("the mount command does not create cache subdirectories")]
fn mount_command_does_not_create_cache_subdirectories(
    run_context_result: &RunContextResult,
) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let mount_command = mount_ssh_command(run_context)?;

    // Verify none of the cache subdirectories are present using the production constant
    for subdir in CACHE_SUBDIRECTORIES {
        let path = format!("/mriya/{subdir}");
        if mount_command.contains(&path) {
            return Err(StepError::Assertion(format!(
                "expected mount command to NOT create cache directory '{path}', got: {mount_command}"
            )));
        }
    }

    Ok(())
}
