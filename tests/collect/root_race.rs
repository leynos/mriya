//! Boundary-race tests for workspace-root directory replacement and
//! digest-time leaf replacement.
//!
//! The root guard checks the root within each command, but replacing the root
//! with another real directory between commands preserves the symlink and
//! `-ef` checks. These tests replace the root directory after the boundary
//! check or after the digest and assert that the captured root identity
//! rejects the changed directory before hashing or transfer. A separate case
//! swaps the declared leaf for a symlink while the digest is hashing and
//! asserts the no-follow digest reports a symbolic link component without
//! reading or copying the outside file.

#![cfg(unix)]

use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};
use mriya::collect::CollectStatus;
use tempfile::TempDir;

use super::{fixture::scenario_in_workspace, race::require_rsync};

/// Returns `Ok(())` when `condition` holds, otherwise an error carrying `message`.
fn ensure(condition: bool, message: impl Into<String>) -> Result<(), String> {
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

#[test]
fn a_workspace_root_replaced_with_another_directory_after_the_precheck_is_rejected()
-> Result<(), String> {
    let (_outside_temp, outside) = outside_directory()?;
    let scenario =
        scenario_in_workspace(&["results/secret.txt"], "/remote").expect("scenario builds");
    scenario
        .runner
        .write_file("results/secret.txt", b"inside")
        .map_err(|error| error.to_string())?;
    scenario
        .runner
        .replace_workspace_root_with_directory_after_precheck("workspace", &outside, "replacement");

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(path.status == CollectStatus::Failed, format!("{path:?}"))?;
    ensure(
        path.attempts == 0,
        format!("no transfer may be attempted after root replacement: {path:?}"),
    )?;
    ensure(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("workspace root changed")),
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
fn a_workspace_root_replaced_with_another_directory_after_the_digest_is_not_collected()
-> Result<(), String> {
    let (_outside_temp, outside) = outside_directory()?;
    let scenario =
        scenario_in_workspace(&["results/secret.txt"], "/remote").expect("scenario builds");
    scenario
        .runner
        .write_file("results/secret.txt", b"inside")
        .map_err(|error| error.to_string())?;
    scenario
        .runner
        .replace_workspace_root_with_directory_after_digest("workspace", &outside, "replacement");

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(
        scenario.read_destination("results/secret.txt").is_err(),
        "a replaced workspace root must not expose the outside secret",
    )?;
    ensure(
        path.status != CollectStatus::Collected,
        format!("the replaced workspace root must not be collected: {path:?}"),
    )?;
    Ok(())
}

#[test]
fn real_rsync_does_not_collect_a_workspace_root_replaced_with_another_directory()
-> Result<(), String> {
    require_rsync()?;
    let (_outside_temp, outside) = outside_directory()?;
    let scenario =
        scenario_in_workspace(&["results/secret.txt"], "/remote").expect("scenario builds");
    scenario.runner.use_real_rsync();
    scenario
        .runner
        .write_file("results/secret.txt", b"inside")
        .map_err(|error| error.to_string())?;
    scenario
        .runner
        .replace_workspace_root_with_directory_after_digest("workspace", &outside, "replacement");

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(
        scenario.read_destination("results/secret.txt").is_err(),
        "real rsync must not copy outside the workspace after a replaced root",
    )?;
    ensure(
        path.status != CollectStatus::Collected,
        format!("real rsync must not collect a replaced root: {path:?}"),
    )?;
    Ok(())
}

#[test]
fn a_symlink_swapped_in_during_the_digest_is_rejected_without_reading_outside() -> Result<(), String>
{
    let (_outside_temp, outside) = outside_directory()?;
    let scenario =
        scenario_in_workspace(&["results/secret.txt"], "/remote").expect("scenario builds");
    scenario
        .runner
        .write_file("results/secret.txt", b"inside")
        .map_err(|error| error.to_string())?;
    let outside_target = outside.join("secret.txt");
    scenario
        .runner
        .replace_with_symlink_during_digest("results/secret.txt", outside_target.as_str());

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(path.status == CollectStatus::Failed, format!("{path:?}"))?;
    ensure(
        path.attempts == 0,
        format!("no transfer may be attempted after digest rejection: {path:?}"),
    )?;
    ensure(
        path.verification.is_none(),
        format!("no verification after digest rejection: {path:?}"),
    )?;
    ensure(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("symbolic link component")),
        format!(
            "the digest must reject a symlink swapped during hashing: {:?}",
            path.last_error
        ),
    )?;
    ensure(
        scenario.runner.rsync_calls() == 0,
        "no rsync call may run after a digest symlink rejection",
    )?;
    ensure(
        scenario.read_destination("results/secret.txt").is_err(),
        "the outside file must not be copied after a digest symlink",
    )?;
    Ok(())
}
