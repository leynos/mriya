//! End-to-end workspace boundary tests for collection.
//!
//! A declared path whose components reach a symbolic link could otherwise
//! make the digest or rsync follow that link out of the workspace. These
//! tests contain real shell checks against a temporary guest tree, and use
//! the installed supported `rsync` binary for the transfer-shaped cases.

#![cfg(unix)]

use std::process::Command;

use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};
use mriya::collect::CollectStatus;
use tempfile::TempDir;

use super::fixture::{scenario, sha256_hex};

/// Creates an outside directory holding a secret file.
fn outside_directory() -> Result<(TempDir, Utf8PathBuf), String> {
    let temp = TempDir::new().map_err(|error| format!("creating outside dir: {error}"))?;
    let path = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .map_err(|path| format!("outside path is not UTF-8: {}", path.display()))?;
    let dir = Dir::open_ambient_dir(&path, ambient_authority())
        .map_err(|error| format!("opening outside dir: {error}"))?;
    dir.write("secret.txt", b"secret")
        .map_err(|error| format!("writing secret: {error}"))?;
    Ok((temp, path))
}

/// Returns `Ok(())` when `condition` holds, otherwise an error carrying
/// `message`.
///
/// These tests return `Result` so setup failures propagate with `?`; this
/// helper reports failed expectations without panicking inside a
/// `Result`-returning function.
fn ensure(condition: bool, message: impl Into<String>) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

/// Fails with installation guidance when the real `rsync` binary is missing.
fn require_rsync() -> Result<(), String> {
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
fn a_symlink_component_escaping_the_workspace_is_rejected() -> Result<(), String> {
    let (_outside_temp, outside) = outside_directory()?;
    let scenario = scenario(&["results/link/secret.txt"]).expect("scenario builds");
    scenario
        .runner
        .write_file("results/.keep", b"keep")
        .map_err(|error| error.to_string())?;
    scenario
        .runner
        .symlink(outside.as_str(), "results/link")
        .map_err(|error| error.to_string())?;

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(path.status == CollectStatus::Failed, format!("{path:?}"))?;
    ensure(
        path.attempts == 0,
        format!("no transfer may be attempted: {path:?}"),
    )?;
    ensure(path.verification.is_none(), format!("{path:?}"))?;
    ensure(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("symbolic link component")),
        format!(
            "the symlink rejection must be reported: {:?}",
            path.last_error
        ),
    )?;
    ensure(
        scenario.runner.rsync_calls() == 0,
        "the boundary check must run before any rsync invocation",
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
fn an_in_workspace_symlink_component_is_still_rejected() -> Result<(), String> {
    let scenario = scenario(&["results/link/data.txt"]).expect("scenario builds");
    scenario
        .runner
        .write_file("actual/data.txt", b"inside")
        .map_err(|error| error.to_string())?;
    scenario
        .runner
        .write_file("results/.keep", b"keep")
        .map_err(|error| error.to_string())?;
    scenario
        .runner
        .symlink("../actual", "results/link")
        .map_err(|error| error.to_string())?;

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(path.status == CollectStatus::Failed, format!("{path:?}"))?;
    ensure(path.attempts == 0, "no transfer may be attempted")?;
    ensure(path.verification.is_none(), "verification must be absent")?;
    ensure(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("symbolic link component")),
        format!(
            "any symlink component must be rejected: {:?}",
            path.last_error
        ),
    )?;
    ensure(
        scenario.runner.rsync_calls() == 0,
        "the boundary check must run before any rsync invocation",
    )?;
    Ok(())
}

#[test]
fn a_declared_symlink_leaf_is_rejected() -> Result<(), String> {
    let scenario = scenario(&["results/link.txt"]).expect("scenario builds");
    scenario
        .runner
        .write_file("results/real.txt", b"real")
        .map_err(|error| error.to_string())?;
    scenario
        .runner
        .symlink("real.txt", "results/link.txt")
        .map_err(|error| error.to_string())?;

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(path.status == CollectStatus::Failed, format!("{path:?}"))?;
    ensure(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("symbolic link component")),
        format!("a symlink leaf must be rejected: {:?}", path.last_error),
    )?;
    Ok(())
}

#[test]
fn real_rsync_collects_and_verifies_a_normal_path() -> Result<(), String> {
    require_rsync()?;
    let scenario = scenario(&["results"]).expect("scenario builds");
    scenario.runner.use_real_rsync();
    let content: Vec<u8> = (0..=255_u8).collect();
    scenario
        .runner
        .write_file("results/data.bin", &content)
        .map_err(|error| error.to_string())?;

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(path.status == CollectStatus::Collected, format!("{path:?}"))?;
    ensure(
        scenario.runner.rsync_calls() >= 2,
        "the digest listing fetch and declared transfer must both run rsync",
    )?;
    let received = scenario
        .read_destination("results/data.bin")
        .map_err(|error| error.to_string())?;
    ensure(received == content, "the collected bytes must match")?;
    let verification = path.verification.as_ref().expect("verification");
    let entry = verification.files.first().expect("one file entry");
    ensure(
        entry.sha256 == sha256_hex(&content),
        "the recorded digest must match",
    )?;
    Ok(())
}

#[test]
fn real_rsync_collects_a_declared_path_with_closing_brackets() -> Result<(), String> {
    require_rsync()?;
    let scenario = scenario(&["results]/file].txt"]).expect("scenario builds");
    scenario.runner.use_real_rsync();
    scenario
        .runner
        .write_file("results]/file].txt", b"bracket payload")
        .map_err(|error| error.to_string())?;
    scenario
        .runner
        .write_file("results]/other.txt", b"other")
        .map_err(|error| error.to_string())?;

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(path.status == CollectStatus::Collected, format!("{path:?}"))?;
    let received = scenario
        .read_destination("results]/file].txt")
        .map_err(|error| error.to_string())?;
    ensure(
        received == b"bracket payload",
        "the closing-bracket file must be copied intact",
    )?;
    ensure(
        scenario.read_destination("results]/other.txt").is_err(),
        "sibling files must remain excluded",
    )?;
    Ok(())
}

#[test]
fn a_large_file_digest_streams_without_a_file_sized_guest_temporary() -> Result<(), String> {
    let scenario = scenario(&["results"]).expect("scenario builds");
    scenario.runner.set_digest_prelude("ulimit -f 4; ");
    let content = vec![b'a'; 8192];
    scenario
        .runner
        .write_file("results/large.bin", &content)
        .map_err(|error| error.to_string())?;

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(path.status == CollectStatus::Collected, format!("{path:?}"))?;
    ensure(
        scenario
            .read_destination("results/large.bin")
            .map_err(|error| error.to_string())?
            == content,
        "the large file must be copied intact",
    )?;
    Ok(())
}

#[test]
fn real_rsync_never_runs_for_a_rejected_symlink_component() -> Result<(), String> {
    require_rsync()?;
    let (_outside_temp, outside) = outside_directory()?;
    let scenario = scenario(&["results/link/secret.txt"]).expect("scenario builds");
    scenario.runner.use_real_rsync();
    scenario
        .runner
        .write_file("results/.keep", b"keep")
        .map_err(|error| error.to_string())?;
    scenario
        .runner
        .symlink(outside.as_str(), "results/link")
        .map_err(|error| error.to_string())?;

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    ensure(path.status == CollectStatus::Failed, format!("{path:?}"))?;
    ensure(
        scenario.runner.rsync_calls() == 0,
        "real rsync must not receive a path rejected by the boundary check",
    )?;
    ensure(
        scenario
            .read_destination("results/link/secret.txt")
            .is_err(),
        "the outside file must not be copied",
    )?;
    Ok(())
}
