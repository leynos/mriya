//! BDD step definitions for cache routing and cache directory management.

use mriya::sync::CACHE_SUBDIRECTORIES;
use rstest_bdd_macros::{given, then};

use super::{
    bdd_steps::{StepError, context},
    test_helpers::{RunContext, RunContextResult},
};

/// Returns the remote payload of the last SSH invocation for the requested
/// command.
///
/// Selecting by the scenario's own `requested_command` is what makes the
/// assertion meaningful: a stale text search that merely excludes the cache
/// release could return a different SSH call and prove nothing about the
/// workload. The payload is the wrapped command, so a scenario can assert the
/// cache-routing preamble that precedes the requested command.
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
        .filter(|inv| inv.program == ssh_bin)
        .find_map(|invocation| {
            let command = invocation.args.last()?.to_string_lossy().into_owned();
            command.contains(requested).then_some(command)
        })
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

/// Finds the first SSH command whose payload contains `needle`.
///
/// The authenticated readiness probe runs before the mount, so the mount is
/// identified by its payload rather than by being the first SSH call.
fn ssh_command_containing(run_context: &RunContext, needle: &str) -> Result<String, StepError> {
    let ssh_bin = run_context.sync_config.ssh_bin.as_str();
    run_context
        .runner
        .invocations()
        .into_iter()
        .filter(|invocation| invocation.program == ssh_bin)
        .find_map(|invocation| {
            let payload = invocation.args.last()?.to_string_lossy().into_owned();
            payload.contains(needle).then_some(payload)
        })
        .ok_or_else(|| StepError::Assertion(format!("missing ssh command containing '{needle}'")))
}

fn mount_ssh_command(run_context: &RunContext) -> Result<String, StepError> {
    ssh_command_containing(run_context, "mount /dev/vdb")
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
