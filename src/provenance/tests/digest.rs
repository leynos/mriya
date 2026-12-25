//! Tree digest tests.
//!
//! These unit tests exercise `src/provenance/digest.rs` by hashing temporary
//! trees with files, directories, symlinks and pinned inputs. They verify that
//! the digest is stable for identical content and sensitive to names, modes
//! and types, so manifest tree digests can identify a staged source faithfully.

use super::{temp_dir, utf8, write};
use crate::provenance::{EntryKind, PinnedInputKind, TreeDigest, digest_tree};

#[test]
fn the_same_contents_in_a_different_creation_order_share_a_digest() {
    let first = temp_dir();
    let second = temp_dir();
    write(first.path(), "a/one.txt", "one");
    write(first.path(), "a/two.txt", "two");
    write(second.path(), "a/two.txt", "two");
    write(second.path(), "a/one.txt", "one");

    let left = digest_tree(&utf8(&first)).expect("the first tree should digest");
    let right = digest_tree(&utf8(&second)).expect("the second tree should digest");

    assert_eq!(left.digest, right.digest);
    assert_eq!(left.file_count, 2);
    assert_canonical(&left);
}

/// Checks the digest is a SHA-256 value recorded from sorted raw path bytes.
fn assert_canonical(digest: &TreeDigest) {
    assert!(digest.digest.starts_with("sha256:"), "{}", digest.digest);
    assert!(
        digest
            .entries
            .is_sorted_by(|a, b| a.path.as_bytes() <= b.path.as_bytes()),
        "entries must be sorted by raw path bytes"
    );
}

#[cfg(unix)]
#[test]
fn a_special_entry_is_recorded_as_other() {
    let dir = temp_dir();
    let fifo = dir.path().join("fifo");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("mkfifo should run");
    assert!(status.success(), "mkfifo should create the fixture");

    let digest = digest_tree(&utf8(&dir)).expect("the tree should digest");
    let entry = digest
        .entries
        .iter()
        .find(|entry| entry.path == "fifo")
        .expect("the special entry");

    assert_eq!(entry.kind, EntryKind::Other);
    assert_eq!(entry.size, 0);
    assert!(entry.sha256.is_none());
}

#[cfg(unix)]
#[test]
fn distinct_non_utf8_symlink_targets_change_the_digest() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};

    use cap_std::{ambient_authority, fs::Dir};

    let first = temp_dir();
    let second = temp_dir();
    for (dir, byte) in [(&first, 0xff_u8), (&second, 0xfe_u8)] {
        let root = Dir::open_ambient_dir(dir.path(), ambient_authority())
            .expect("the fixture directory should open");
        std::os::unix::fs::symlink(
            OsStr::from_bytes(&[b't', b'a', b'r', b'g', b'e', b't', b'-', byte]),
            dir.path().join("link"),
        )
        .expect("the non-UTF-8 symlink should be created");
        drop(root);
    }

    let left = digest_tree(&utf8(&first)).expect("the first tree should digest");
    let right = digest_tree(&utf8(&second)).expect("the second tree should digest");
    let target = |digest: &crate::provenance::TreeDigest| {
        digest
            .entries
            .iter()
            .find(|entry| entry.kind == EntryKind::Symlink)
            .and_then(|entry| entry.target.clone())
            .expect("the symlink target")
    };

    assert_ne!(target(&left), target(&right));
    assert_ne!(left.digest, right.digest);
}

#[cfg(unix)]
#[test]
fn a_name_that_is_not_utf8_is_recorded_losslessly() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};

    use cap_std::{ambient_authority, fs::Dir};

    let dir = temp_dir();
    let root = Dir::open_ambient_dir(dir.path(), ambient_authority())
        .expect("the fixture directory should open");
    let name = OsStr::from_bytes(b"bad-\xff-name.txt");
    root.write(name, b"contents")
        .expect("the non-UTF-8 fixture file should write");

    let digest = digest_tree(&utf8(&dir)).expect("the tree should digest");
    let entry = digest
        .entries
        .iter()
        .find(|entry| entry.path_is_hex)
        .expect("the non-UTF-8 name must be recorded");

    assert_eq!(
        (
            entry.path.as_str(),
            entry.kind,
            entry.size,
            digest.file_count
        ),
        ("6261642dff2d6e616d652e747874", EntryKind::File, 8, 1)
    );
}

#[test]
fn changing_a_files_contents_changes_the_digest() {
    let dir = temp_dir();
    write(dir.path(), "file.txt", "before");
    let before = digest_tree(&utf8(&dir)).expect("the tree should digest");

    write(dir.path(), "file.txt", "after");
    let after = digest_tree(&utf8(&dir)).expect("the changed tree should digest");

    assert_ne!(before.digest, after.digest);
}

#[test]
fn an_empty_tree_has_a_stable_non_empty_digest() {
    let dir = temp_dir();
    let digest = digest_tree(&utf8(&dir)).expect("the empty tree should digest");

    assert!(digest.digest.starts_with("sha256:"));
    assert_eq!(digest.file_count, 0);
    assert_eq!(digest.total_bytes, 0);
    assert_eq!(digest.entries.len(), 0);
}

#[cfg(unix)]
#[test]
fn a_symlink_is_recorded_by_target_and_never_followed() {
    let dir = temp_dir();
    write(dir.path(), "target.txt", "contents outside the link");
    super::symlink(dir.path(), "link", "target.txt");

    let digest = digest_tree(&utf8(&dir)).expect("the tree should digest");
    let link = digest
        .entries
        .iter()
        .find(|entry| entry.path == "link")
        .expect("the link entry");

    assert_eq!(link.kind, EntryKind::Symlink);
    assert_eq!(link.target.as_deref(), Some("target.txt"));
    assert!(link.sha256.is_none());
    assert_eq!(digest.file_count, 1);
}

#[cfg(unix)]
#[test]
fn a_regular_files_mode_is_recorded() {
    let dir = temp_dir();
    write(dir.path(), "script.sh", "#!/bin/sh\n");
    super::set_mode(dir.path(), "script.sh", 0o755);

    let digest = digest_tree(&utf8(&dir)).expect("the tree should digest");
    let script = digest
        .entries
        .iter()
        .find(|entry| entry.path == "script.sh")
        .expect("the script entry");

    assert_eq!(script.mode & 0o777, 0o755);
}

#[test]
fn top_level_lockfiles_and_toolchains_are_pinned() {
    let dir = temp_dir();
    write(dir.path(), "Cargo.lock", "lock contents");
    write(dir.path(), "rust-toolchain.toml", "[toolchain]\n");
    write(dir.path(), "nested/Cargo.lock", "not a top-level pin");

    let digest = digest_tree(&utf8(&dir)).expect("the tree should digest");

    assert!(
        digest
            .pinned_inputs
            .iter()
            .any(|pin| pin.kind == PinnedInputKind::Lockfile && pin.path == "Cargo.lock")
    );
    assert!(digest.pinned_inputs.iter().any(|pin| {
        pin.kind == PinnedInputKind::Toolchain && pin.path == "rust-toolchain.toml"
    }));
    assert!(
        digest
            .pinned_inputs
            .iter()
            .all(|pin| pin.path != "nested/Cargo.lock"),
        "only root-level pins are recorded"
    );
    assert_eq!(digest.pinned_inputs.len(), 2);
}

#[test]
fn a_pinned_input_digest_matches_the_file_contents() {
    let dir = temp_dir();
    write(dir.path(), "Cargo.lock", "pin me");

    let digest = digest_tree(&utf8(&dir)).expect("the tree should digest");
    let pin = digest
        .pinned_inputs
        .iter()
        .find(|pin| pin.path == "Cargo.lock")
        .expect("the lockfile pin");
    let file = digest
        .entries
        .iter()
        .find(|entry| entry.path == "Cargo.lock")
        .expect("the lockfile entry");

    assert_eq!(pin.sha256, file.sha256.clone().expect("a file hash"));
    assert_eq!(pin.size_bytes, 6);
}

#[cfg(unix)]
#[test]
fn an_absolute_symlink_records_its_target_without_resolving_it() {
    let dir = temp_dir();
    super::symlink(dir.path(), "absolute", "/opt/tool");

    let digest = digest_tree(&utf8(&dir)).expect("the tree should digest");
    let link = digest
        .entries
        .iter()
        .find(|entry| entry.path == "absolute")
        .expect("the link entry");

    assert_eq!(link.kind, EntryKind::Symlink);
    assert_eq!(link.target.as_deref(), Some("/opt/tool"));
}

#[cfg(unix)]
#[test]
fn changing_the_root_mode_alone_changes_the_digest() {
    let dir = temp_dir();
    write(dir.path(), "file.txt", "same");
    super::set_root_mode(dir.path(), 0o700);
    let private = digest_tree(&utf8(&dir)).expect("the private tree should digest");

    super::set_root_mode(dir.path(), 0o755);
    let shared = digest_tree(&utf8(&dir)).expect("the shared tree should digest");

    assert_ne!(private.digest, shared.digest);
}

use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    /// Any creation order of the same generated files yields one digest, and
    /// changing one byte of content changes it.
    #[test]
    fn generated_file_sets_are_order_independent_and_content_sensitive(
        files in prop::collection::vec(("[a-c]{1,3}\\.txt", "[a-c]{0,8}"), 1..5),
    ) {
        let forward = temp_dir();
        let reverse = temp_dir();
        // The index makes every generated name unique, so the creation order
        // cannot be confused with the final contents.
        let named = files
            .iter()
            .enumerate()
            .map(|(index, (name, contents))| (format!("{index}-{name}"), contents))
            .collect::<Vec<_>>();
        for (name, contents) in &named {
            write(forward.path(), name, contents);
        }
        for (name, contents) in named.iter().rev() {
            write(reverse.path(), name, contents);
        }
        let left = digest_tree(&utf8(&forward)).expect("the first digest");
        let right = digest_tree(&utf8(&reverse)).expect("the second digest");
        prop_assert_eq!(&left.digest, &right.digest);

        let (name, _) = named.first().expect("at least one file");
        write(forward.path(), name, "z");
        let changed = digest_tree(&utf8(&forward)).expect("the changed digest");
        prop_assert_ne!(&left.digest, &changed.digest);
    }
}
