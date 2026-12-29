//! Tests for the measurement helpers that do not contact a provider.

use std::time::{Duration, Instant};

use camino::Utf8Path;
use cap_std::{ambient_authority, fs::PermissionsExt as _, fs_utf8::Dir};

use super::{
    super::{
        campaign::{
            SharedObserver,
            attempt_deadline,
            current_directory,
            retained_storage,
            tree_pin,
        },
        observe::{Observation, RecordingObserver, RunObserver},
        record::PhaseKind,
    },
    support::probe_report,
};

#[test]
fn a_mounted_cache_is_retained_storage_for_the_attempt_lifetime() {
    let mut probe = probe_report();
    probe.cache_mounted = true;
    probe.cache_total_bytes = 8192;
    let retained = retained_storage(&probe, 100);
    let [storage] = retained.as_slice() else {
        panic!("expected one retained class, got {}", retained.len());
    };
    assert_eq!(storage.class, "block-ssd");
    assert_eq!(storage.bytes, 8192);
    assert_eq!(storage.held_nanos, 100);
}

#[test]
fn an_unmounted_or_zero_capacity_cache_is_not_charged() {
    let mut probe = probe_report();
    probe.cache_mounted = false;
    assert_eq!(retained_storage(&probe, 100), Vec::new());
    probe.cache_mounted = true;
    probe.cache_total_bytes = 0;
    assert_eq!(retained_storage(&probe, 100), Vec::new());
}

#[test]
fn an_attempt_deadline_is_anchored_at_its_start() {
    let start = Instant::now();
    let deadline = attempt_deadline(start, 5_000_000_000).expect("a representable deadline");
    assert_eq!(deadline, start + Duration::from_secs(5));
}

#[test]
fn the_working_directory_is_reported_as_utf8() {
    let observed = current_directory().expect("the test working directory is UTF-8");
    let working_directory = std::env::current_dir().expect("the working directory reads");
    let expected = Utf8Path::from_path(&working_directory).expect("the working directory is UTF-8");
    assert_eq!(observed.as_path(), expected);
}

#[test]
fn the_shared_observer_forwards_to_its_recorder() {
    let recorder = std::sync::Arc::new(RecordingObserver::default());
    let observer = SharedObserver(recorder.clone());
    observer.observe(Observation::PhaseStarted(PhaseKind::Sync));
    assert_eq!(recorder.observations().len(), 1);
}

/// Runs `git` in `directory`, failing the test when it exits non-zero.
fn git(directory: &Utf8Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.test"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", directory.as_str())
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} failed");
}

#[test]
fn a_tree_pin_records_the_commit_and_detects_a_dirty_tree() {
    let temporary = tempfile::tempdir().expect("a temporary directory");
    let directory = Utf8Path::from_path(temporary.path())
        .expect("the temporary path is UTF-8")
        .to_owned();
    let handle = Dir::open_ambient_dir(&directory, ambient_authority())
        .expect("the temporary directory opens");
    handle.write("README.md", "hello").expect("the file writes");
    git(&directory, &["init", "-q"]);
    git(&directory, &["add", "."]);
    git(&directory, &["commit", "-q", "-m", "initial"]);

    let clean = tree_pin(&directory, "rsync").expect("the clean tree pins");
    assert_eq!(
        (
            clean.commit.len(),
            clean.file_count,
            clean.size_bytes,
            clean.dirty
        ),
        (40, 1, 5, false)
    );
    assert!(clean.tree_digest.starts_with("content-fnv64:") && clean.remote.is_empty());

    handle
        .write("README.md", "hello again")
        .expect("the file rewrites");
    let dirty = tree_pin(&directory, "rsync").expect("the dirty tree pins");
    assert!(dirty.dirty && dirty.commit == clean.commit && dirty.tree_digest != clean.tree_digest);
}

#[test]
fn a_tree_pin_reports_a_missing_rsync_binary() {
    let temporary = tempfile::tempdir().expect("a temporary directory");
    let directory = Utf8Path::from_path(temporary.path())
        .expect("the temporary path is UTF-8")
        .to_owned();
    let handle = Dir::open_ambient_dir(&directory, ambient_authority())
        .expect("the temporary directory opens");
    handle.write("README.md", "hello").expect("the file writes");
    git(&directory, &["init", "-q"]);
    git(&directory, &["add", "."]);
    git(&directory, &["commit", "-q", "-m", "initial"]);

    let error = tree_pin(&directory, "/nonexistent/mriya-rsync-binary")
        .expect_err("a missing rsync binary cannot list the tree");
    assert!(error.contains("rsync listing"), "{error}");
}

#[test]
fn a_tree_pin_reports_a_failing_rsync_binary() {
    let temporary = tempfile::tempdir().expect("a temporary directory");
    let directory = Utf8Path::from_path(temporary.path())
        .expect("the temporary path is UTF-8")
        .to_owned();
    let handle = Dir::open_ambient_dir(&directory, ambient_authority())
        .expect("the temporary directory opens");
    handle.write("README.md", "hello").expect("the file writes");
    git(&directory, &["init", "-q"]);
    git(&directory, &["add", "."]);
    git(&directory, &["commit", "-q", "-m", "initial"]);
    handle
        .write("failing-rsync", "#!/bin/sh\nexit 1\n")
        .expect("the script writes");
    handle
        .set_permissions("failing-rsync", cap_std::fs::Permissions::from_mode(0o755))
        .expect("the script is executable");

    let error = tree_pin(&directory, &directory.join("failing-rsync").into_string())
        .expect_err("a failing rsync cannot list the tree");
    assert!(error.contains("rsync listing failed"), "{error}");
}

#[test]
fn a_tree_pin_requires_a_git_repository() {
    let temporary = tempfile::tempdir().expect("a temporary directory");
    let directory = Utf8Path::from_path(temporary.path())
        .expect("the temporary path is UTF-8")
        .to_owned();

    let error =
        tree_pin(&directory, "rsync").expect_err("a directory without Git cannot be pinned");
    assert!(error.contains("git rev-parse HEAD failed"), "{error}");
}
