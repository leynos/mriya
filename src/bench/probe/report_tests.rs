//! Regression tests for the cache content identity's failure handling.

use std::{path::Path, process::Command};

use cap_std::{ambient_authority, fs::PermissionsExt, fs_utf8::Dir};
use tempfile::TempDir;

use super::CACHE_DIGEST_SCRIPT;

/// Runs the digest fragment for `cache`, optionally with a different PATH.
fn digest(cache: &Path, search_path: Option<&Path>) -> Result<String, String> {
    let command = format!("cache='{}'; {CACHE_DIGEST_SCRIPT}", cache.display());
    let mut process = Command::new("sh");
    process.arg("-c").arg(command);
    if let Some(directory) = search_path {
        let existing = std::env::var("PATH").unwrap_or_default();
        process.env("PATH", format!("{}:{existing}", directory.display()));
    }
    let output = process.output().map_err(|err| err.to_string())?;
    let stdout = String::from_utf8(output.stdout).map_err(|err| err.to_string())?;
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("cache_digest="))
        .map(str::to_owned)
        .ok_or_else(|| String::from("the script printed no cache digest"))
}

/// Writes `contents` at `relative` under `root`.
fn write(root: &TempDir, relative: &str, contents: &str) -> Result<(), String> {
    let path = camino::Utf8Path::from_path(root.path())
        .ok_or_else(|| String::from("temp path is not UTF-8"))?;
    let dir = Dir::open_ambient_dir(path, ambient_authority()).map_err(|err| err.to_string())?;
    if let Some((parent, _)) = relative.rsplit_once('/') {
        dir.create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    dir.write(relative, contents).map_err(|err| err.to_string())
}

/// Creates a symlink `link` with `target` under `root`.
fn symlink(root: &TempDir, target: &str, link: &str) -> Result<(), String> {
    let path = camino::Utf8Path::from_path(root.path())
        .ok_or_else(|| String::from("temp path is not UTF-8"))?;
    let dir = Dir::open_ambient_dir(path, ambient_authority()).map_err(|err| err.to_string())?;
    dir.symlink(target, link).map_err(|err| err.to_string())
}

#[test]
fn the_cache_identity_depends_on_contents_not_the_mount_path() {
    let first = TempDir::new().expect("first temp dir");
    let second = TempDir::new().expect("second temp dir");
    write(&first, "pkg/lib.rs", "same").expect("first file");
    write(&second, "pkg/lib.rs", "same").expect("second file");
    let left = digest(first.path(), None).expect("first digest");
    let right = digest(second.path(), None).expect("second digest");
    assert_eq!(left, right);
    assert_eq!(left.len(), 64);

    write(&second, "pkg/lib.rs", "different").expect("changed second file");
    assert_ne!(
        left,
        digest(second.path(), None).expect("changed second digest")
    );

    // A newline inside a symlink target must not be able to imitate a
    // second record: one link to `b\nlink c -> d` is not the pair
    // `a -> b` and `c -> d`.
    let nested = TempDir::new().expect("nested temp dir");
    let split = TempDir::new().expect("split temp dir");
    symlink(&nested, "b\nlink c -> d", "a").expect("nested link");
    symlink(&split, "b", "a").expect("first split link");
    symlink(&split, "d", "c").expect("second split link");
    assert_ne!(
        digest(nested.path(), None).expect("nested digest"),
        digest(split.path(), None).expect("split digest")
    );

    // Swapping two targets must change the identity: sorting paths and
    // targets separately would lose which target belongs to which path.
    // Both fixtures hold the same two link paths and differ only in their
    // targets.
    let paired = TempDir::new().expect("paired temp dir");
    let swapped = TempDir::new().expect("swapped temp dir");
    symlink(&paired, "left", "x").expect("first paired link");
    symlink(&paired, "right", "y").expect("second paired link");
    symlink(&swapped, "right", "x").expect("first swapped link");
    symlink(&swapped, "left", "y").expect("second swapped link");
    assert_ne!(
        digest(paired.path(), None).expect("paired digest"),
        digest(swapped.path(), None).expect("swapped digest")
    );

    // Identical links under different cache roots, and a repeated probe of
    // one root, must produce the same identity: no temporary path may leak
    // into the digest.
    let linked_one = TempDir::new().expect("first linked temp dir");
    let linked_two = TempDir::new().expect("second linked temp dir");
    symlink(&linked_one, "dest", "link").expect("first linked");
    symlink(&linked_two, "dest", "link").expect("second linked");
    let repeated = digest(linked_one.path(), None).expect("linked digest");
    assert_eq!(
        repeated,
        digest(linked_two.path(), None).expect("second linked digest")
    );
    assert_eq!(
        repeated,
        digest(linked_one.path(), None).expect("repeated linked digest")
    );

    // A trailing newline in a target is part of its bytes and must not be
    // stripped by command substitution.
    let plain = TempDir::new().expect("plain temp dir");
    let newline = TempDir::new().expect("newline temp dir");
    symlink(&plain, "dest", "link").expect("plain link");
    symlink(&newline, "dest\n", "link").expect("newline link");
    assert_ne!(
        digest(plain.path(), None).expect("plain digest"),
        digest(newline.path(), None).expect("newline digest")
    );
}

#[test]
fn a_hashing_failure_reports_unavailable() {
    let cache = TempDir::new().expect("cache dir");
    write(&cache, "file", "data").expect("file");
    let fake = TempDir::new().expect("fake bin");
    let fake_path = camino::Utf8Path::from_path(fake.path()).expect("utf8 temp path");
    let dir = Dir::open_ambient_dir(fake_path, ambient_authority()).expect("fake dir");
    dir.write("sha256sum", "#!/bin/sh\nexit 1\n")
        .expect("fake sha256sum");
    dir.set_permissions("sha256sum", cap_std::fs::Permissions::from_mode(0o755))
        .expect("executable");
    assert_eq!(
        digest(cache.path(), Some(fake.path())).expect("digest"),
        "unavailable"
    );
}
