//! Provenance fixtures and test modules.
//!
//! This module owns the shared temporary-repository, file-writing and
//! syncer fixtures for the provenance unit tests, and declares the test
//! submodules. The fixtures let the digest, staging, Git and manifest tests
//! run against real local files and repositories without touching the user's
//! working tree.

use std::{io::Write as _, path::Path};

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs::PermissionsExt as _, fs_utf8::Dir};
use tempfile::TempDir;

use crate::sync::{ProcessCommandRunner, SyncConfig, Syncer};

mod digest;
mod git;
mod git_metadata;
mod manifest;
mod ref_content;
mod ref_errors;
mod ref_paths;
mod staging;
mod staging_seam;

/// Creates a temporary directory usable as a source tree.
pub(super) fn temp_dir() -> TempDir { TempDir::new().expect("a temporary directory") }

/// Converts a temporary directory's path to UTF-8.
pub(super) fn utf8(dir: &TempDir) -> Utf8PathBuf {
    Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).expect("a UTF-8 temporary path")
}

/// Opens a fixture directory through a capability handle.
fn fixture_dir(dir: &Path) -> Dir {
    let path = Utf8Path::from_path(dir).expect("a UTF-8 fixture path");
    Dir::open_ambient_dir(path, ambient_authority()).expect("the fixture directory")
}

/// Writes `contents` to `dir/relative`, creating parent directories.
pub(super) fn write(dir: &Path, relative: &str, contents: &str) {
    let root = fixture_dir(dir);
    if let Some(parent) = Utf8Path::new(relative).parent()
        && !parent.as_str().is_empty()
    {
        root.create_dir_all(parent)
            .expect("the fixture parent directory");
    }
    let mut file = root.create(relative).expect("the fixture file");
    file.write_all(contents.as_bytes())
        .expect("the fixture contents");
}

/// Reads `dir/relative` as text.
pub(super) fn read(dir: &Path, relative: &str) -> String {
    fixture_dir(dir)
        .read_to_string(relative)
        .expect("the fixture file")
}

/// Reads an absolute UTF-8 path as text.
pub(super) fn read_absolute(path: &Utf8Path) -> String {
    let parent = path.parent().expect("the file has a parent");
    let name = path.file_name().expect("the file has a name");
    fixture_dir(parent.as_std_path())
        .read_to_string(name)
        .expect("the fixture file")
}

/// Returns the number of entries directly below `dir`.
pub(super) fn entry_count(dir: &Path) -> usize {
    fixture_dir(dir)
        .read_dir(".")
        .expect("the fixture directory lists")
        .count()
}

/// Sets `dir/relative`'s Unix mode.
#[cfg(unix)]
pub(super) fn set_mode(dir: &Path, relative: &str, mode: u32) {
    fixture_dir(dir)
        .set_permissions(relative, cap_std::fs::Permissions::from_mode(mode))
        .expect("the fixture mode");
}

/// Sets the fixture root directory's Unix mode.
#[cfg(unix)]
pub(super) fn set_root_mode(dir: &Path, mode: u32) {
    fixture_dir(dir)
        .set_permissions(".", cap_std::fs::Permissions::from_mode(mode))
        .expect("the fixture root mode");
}

/// Returns `path`'s Unix permission bits.
#[cfg(unix)]
pub(super) fn mode_of(path: &Utf8Path) -> u32 {
    let parent = path.parent().expect("the file has a parent");
    let name = path.file_name().expect("the file has a name");
    fixture_dir(parent.as_std_path())
        .symlink_metadata(name)
        .expect("the fixture metadata")
        .permissions()
        .mode()
        & 0o777
}

/// Asserts a staged root sits under an owner-only parent and carries the
/// source's mode, so the privacy boundary survives archive-mode copying.
#[cfg(unix)]
pub(super) fn assert_private_parent(root: &Utf8Path) {
    let parent = root.parent().expect("the staged root's parent");
    assert_eq!(mode_of(parent), 0o700, "the parent stays private");
    assert_eq!(root.file_name(), Some("source"));
    assert_eq!(mode_of(root), 0o755);
}

/// Creates a symbolic link at `dir/link` pointing at `target`.
#[cfg(unix)]
pub(super) fn symlink(dir: &Path, link: &str, target: &str) {
    fixture_dir(dir)
        .symlink_contents(target, link)
        .expect("the fixture symlink");
}

/// Runs a Git command expected to succeed and returns trimmed standard output.
///
/// Repository selectors are removed from the child so an inherited absolute
/// `GIT_DIR` cannot redirect the fixture at an unrelated repository, matching
/// how the production probe isolates its children.
pub(super) fn git(dir: &Utf8Path, args: &[&str]) -> String {
    let mut command = std::process::Command::new("git");
    command.arg("-C").arg(dir.as_std_path()).args(args);
    for name in super::git::REPOSITORY_ENV {
        command.env_remove(name);
    }
    let output = command.output().expect("git should start");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Creates a repository with one commit containing `files`.
pub(super) fn init_repo(dir: &Utf8Path, files: &[(&str, &str)]) -> String {
    git(dir, &["init", "-q"]);
    for (name, contents) in files {
        write(dir.as_std_path(), name, contents);
    }
    git(dir, &["add", "-A"]);
    git(
        dir,
        &[
            "-c",
            "user.name=Provenance Test",
            "-c",
            "user.email=provenance@example.invalid",
            "commit",
            "--no-gpg-sign",
            "-q",
            "-m",
            "fixture",
        ],
    );
    git(dir, &["rev-parse", "HEAD"])
}

/// Returns a validated sync configuration pointed at local temporary paths.
pub(super) fn sync_config() -> SyncConfig {
    SyncConfig {
        rsync_bin: String::from("rsync"),
        ssh_bin: String::from("ssh"),
        ssh_user: String::from("ubuntu"),
        remote_path: String::from("/remote/project"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: true,
        create_cache_directories: true,
    }
}

/// Builds a syncer using the real process runner.
pub(super) fn syncer() -> Syncer<ProcessCommandRunner> {
    Syncer::new(sync_config(), ProcessCommandRunner).expect("the sync configuration is valid")
}
