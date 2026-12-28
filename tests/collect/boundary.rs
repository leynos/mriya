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
    assert_eq!(path.status, CollectStatus::Failed, "{path:?}");
    assert_eq!(path.attempts, 0, "no transfer may be attempted: {path:?}");
    assert!(path.verification.is_none(), "{path:?}");
    assert!(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("symbolic link component")),
        "the symlink rejection must be reported: {:?}",
        path.last_error
    );
    assert_eq!(
        scenario.runner.rsync_calls(),
        0,
        "the boundary check must run before any rsync invocation"
    );
    assert!(
        scenario
            .read_destination("results/link/secret.txt")
            .is_err(),
        "the outside file must not be copied"
    );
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
    assert_eq!(path.status, CollectStatus::Failed, "{path:?}");
    assert_eq!(path.attempts, 0);
    assert!(path.verification.is_none());
    assert!(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("symbolic link component")),
        "any symlink component must be rejected: {:?}",
        path.last_error
    );
    assert_eq!(scenario.runner.rsync_calls(), 0);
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
    assert_eq!(path.status, CollectStatus::Failed, "{path:?}");
    assert!(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("symbolic link component")),
        "a symlink leaf must be rejected: {:?}",
        path.last_error
    );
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
    assert_eq!(path.status, CollectStatus::Collected, "{path:?}");
    assert!(
        scenario.runner.rsync_calls() >= 2,
        "the digest listing fetch and declared transfer must both run rsync"
    );
    assert_eq!(
        scenario
            .read_destination("results/data.bin")
            .map_err(|error| error.to_string())?,
        content
    );
    let verification = path.verification.as_ref().expect("verification");
    let entry = verification.files.first().expect("one file entry");
    assert_eq!(entry.sha256, sha256_hex(&content));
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
    assert_eq!(path.status, CollectStatus::Failed, "{path:?}");
    assert_eq!(
        scenario.runner.rsync_calls(),
        0,
        "real rsync must not receive a path rejected by the boundary check"
    );
    assert!(
        scenario
            .read_destination("results/link/secret.txt")
            .is_err(),
        "the outside file must not be copied"
    );
    Ok(())
}
