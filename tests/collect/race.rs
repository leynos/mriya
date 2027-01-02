//! Boundary-race tests that replace a component between validation and access.
//!
//! A guest process can change the workspace after the early precheck and
//! before the digest walk, or after the digest and before rsync. These tests
//! replace a checked directory with a symlink at those exact points and assert
//! that no file outside the workspace is hashed or copied, both with the test
//! double and with the installed rsync binary for the transfer.

#![cfg(unix)]

use std::process::Command;

use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};
use mriya::collect::CollectStatus;
use tempfile::TempDir;

use super::fixture::scenario_in_workspace;

/// Returns `Ok(())` when `condition` holds, otherwise an error carrying `message`.
pub(super) fn ensure(condition: bool, message: impl Into<String>) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

/// Creates an outside directory holding a secret file.
fn outside_directory() -> Result<(TempDir, Utf8PathBuf), String> {
    let temp = TempDir::new().map_err(|error| format!("creating outside dir: {error}"))?;
    let path = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .map_err(|path| format!("outside path is not UTF-8: {}", path.display()))?;
    let dir = Dir::open_ambient_dir(&path, ambient_authority())
        .map_err(|error| format!("opening outside dir: {error}"))?;
    dir.create_dir_all("results")
        .map_err(|error| format!("creating outside results dir: {error}"))?;
    dir.write("secret.txt", b"secret")
        .map_err(|error| format!("writing secret: {error}"))?;
    dir.write("results/secret.txt", b"secret")
        .map_err(|error| format!("writing outside results secret: {error}"))?;
    Ok((temp, path))
}

/// Fails with installation guidance when the real `rsync` binary is missing.
pub(super) fn require_rsync() -> Result<(), String> {
    let output = Command::new("rsync")
        .arg("--version")
        .output()
        .map_err(|error| {
            format!(
                "the real-rsync collection test needs an rsync binary on PATH; install \
                 rsync (for example with `sudo apt-get install rsync`) and retry: {error}"
            )
        })?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "rsync --version failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

#[test]
fn a_component_replaced_after_the_precheck_is_rejected_by_the_digest_walk() -> Result<(), String> {
    let (_outside_temp, outside) = outside_directory()?;
    let scenario =
        scenario_in_workspace(&["results/link/secret.txt"], "/remote").expect("scenario builds");
    scenario
        .runner
        .write_file("results/link/data.txt", b"inside")
        .map_err(|error| error.to_string())?;
    scenario
        .runner
        .replace_with_symlink_after_precheck("results/link", outside.as_str());

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(path.status == CollectStatus::Failed, format!("{path:?}"))?;
    ensure(
        path.attempts == 0,
        format!("no transfer may be attempted: {path:?}"),
    )?;
    ensure(
        path.verification.is_none(),
        format!("no verification: {path:?}"),
    )?;
    ensure(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("symbolic link component")),
        format!(
            "the digest walk must reject the raced symlink: {:?}",
            path.last_error
        ),
    )?;
    ensure(
        scenario.runner.rsync_calls() == 0,
        "no rsync call may run after the digest boundary rejection",
    )?;
    ensure(
        scenario
            .read_destination("results/link/secret.txt")
            .is_err(),
        "the outside file must not be copied",
    )?;
    Ok(())
}

#[test]
fn a_component_replaced_after_the_digest_is_not_followed_by_the_transfer() -> Result<(), String> {
    let (_outside_temp, outside) = outside_directory()?;
    let scenario =
        scenario_in_workspace(&["results/link/secret.txt"], "/remote").expect("scenario builds");
    scenario
        .runner
        .write_file("results/link/data.txt", b"inside")
        .map_err(|error| error.to_string())?;
    scenario
        .runner
        .replace_with_symlink_after_digest("results/link", outside.as_str());

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(
        scenario
            .read_destination("results/link/secret.txt")
            .is_err(),
        "the outside file must not be copied after a raced transfer",
    )?;
    ensure(
        path.status != CollectStatus::Collected,
        "a raced transfer must not be reported as collected: {path:?}",
    )?;
    Ok(())
}

#[test]
fn real_rsync_does_not_follow_a_component_replaced_after_the_digest() -> Result<(), String> {
    require_rsync()?;
    let (_outside_temp, outside) = outside_directory()?;
    let scenario =
        scenario_in_workspace(&["results/link/secret.txt"], "/remote").expect("scenario builds");
    scenario.runner.use_real_rsync();
    scenario
        .runner
        .write_file("results/link/data.txt", b"inside")
        .map_err(|error| error.to_string())?;
    scenario
        .runner
        .replace_with_symlink_after_digest("results/link", outside.as_str());

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(
        scenario
            .read_destination("results/link/secret.txt")
            .is_err(),
        "real rsync must not copy outside the workspace after a raced symlink",
    )?;
    ensure(
        path.status != CollectStatus::Collected,
        format!("real rsync must not report a raced transfer as collected: {path:?}"),
    )?;
    Ok(())
}

#[test]
fn a_directory_replaced_after_the_digest_cannot_expose_outside_files() -> Result<(), String> {
    require_rsync()?;
    let (_outside_temp, outside) = outside_directory()?;
    let scenario =
        scenario_in_workspace(&["results/secret.txt"], "/remote").expect("scenario builds");
    scenario.runner.use_real_rsync();
    scenario
        .runner
        .write_file("results/data.txt", b"inside")
        .map_err(|error| error.to_string())?;
    scenario
        .runner
        .replace_with_symlink_after_digest("results", outside.as_str());

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(
        scenario.read_destination("results/secret.txt").is_err(),
        "a replaced results directory must not expose the outside secret",
    )?;
    ensure(
        path.status != CollectStatus::Collected,
        format!("the raced path must not be collected: {path:?}"),
    )?;
    Ok(())
}

#[test]
fn a_workspace_root_replaced_after_the_precheck_is_rejected_by_the_digest_walk()
-> Result<(), String> {
    let (_outside_temp, outside) = outside_directory()?;
    let scenario =
        scenario_in_workspace(&["results/secret.txt"], "/remote").expect("scenario builds");
    scenario
        .runner
        .write_file("results/data.txt", b"inside")
        .map_err(|error| error.to_string())?;
    scenario
        .runner
        .replace_workspace_root_after_precheck("workspace", outside.as_str());

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(path.status == CollectStatus::Failed, format!("{path:?}"))?;
    ensure(
        path.attempts == 0,
        format!("no transfer may be attempted after root rejection: {path:?}"),
    )?;
    ensure(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("symbolic link component")),
        format!(
            "the guarded digest must reject the replaced root: {:?}",
            path.last_error
        ),
    )?;
    ensure(
        scenario.runner.rsync_calls() == 0,
        "no rsync call may run after a replaced workspace root is rejected",
    )?;
    ensure(
        scenario.read_destination("results/secret.txt").is_err(),
        "the outside file must not be copied after a replaced root",
    )?;
    Ok(())
}

#[test]
fn a_workspace_root_replaced_after_the_digest_is_not_followed_by_the_transfer() -> Result<(), String>
{
    let (_outside_temp, outside) = outside_directory()?;
    let scenario =
        scenario_in_workspace(&["results/secret.txt"], "/remote").expect("scenario builds");
    scenario
        .runner
        .write_file("results/data.txt", b"inside")
        .map_err(|error| error.to_string())?;
    scenario
        .runner
        .replace_workspace_root_after_digest("workspace", outside.as_str());

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(
        scenario.read_destination("results/secret.txt").is_err(),
        "a replaced workspace root must not expose the outside secret",
    )?;
    ensure(
        path.status != CollectStatus::Collected,
        "the raced workspace root must not be collected: {path:?}",
    )?;
    Ok(())
}

#[test]
fn real_rsync_does_not_follow_a_workspace_root_replaced_after_the_digest() -> Result<(), String> {
    require_rsync()?;
    let (_outside_temp, outside) = outside_directory()?;
    let scenario =
        scenario_in_workspace(&["results/secret.txt"], "/remote").expect("scenario builds");
    scenario.runner.use_real_rsync();
    scenario
        .runner
        .write_file("results/data.txt", b"inside")
        .map_err(|error| error.to_string())?;
    scenario
        .runner
        .replace_workspace_root_after_digest("workspace", outside.as_str());

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(
        scenario.read_destination("results/secret.txt").is_err(),
        "real rsync must not copy outside the workspace after a replaced root",
    )?;
    ensure(
        path.status != CollectStatus::Collected,
        "real rsync must not report a replaced root as collected: {path:?}",
    )?;
    Ok(())
}
