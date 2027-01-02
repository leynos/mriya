//! Ref staging of committed names that are not valid UTF-8.

#![cfg(unix)]

use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};

use cap_std::ambient_authority;

use super::{git, init_repo, temp_dir, utf8};
use crate::{provenance::stage_ref, sync::ProcessCommandRunner};

/// A committed name outside UTF-8 must survive extraction and the membership
/// check; the digest records it as hex and Git quotes it in `ls-tree`.
#[test]
fn a_non_utf8_committed_name_survives_staging() {
    let repository = temp_dir();
    let repository_path = utf8(&repository);
    init_repo(&repository_path, &[("plain.txt", "plain")]);
    let working_tree = cap_std::fs::Dir::open_ambient_dir(repository.path(), ambient_authority())
        .expect("the repository directory");
    let name = OsStr::from_bytes(b"bad-\xff.txt");
    working_tree
        .write(name, "bytes")
        .expect("the non-UTF-8 file");
    git(&repository_path, &["add", "-A"]);
    git(
        &repository_path,
        &[
            "-c",
            "user.name=Provenance Test",
            "-c",
            "user.email=provenance@example.invalid",
            "commit",
            "--no-gpg-sign",
            "-q",
            "-m",
            "non-utf8",
        ],
    );

    let staged = stage_ref(&repository_path, "HEAD", &ProcessCommandRunner)
        .expect("a non-UTF-8 committed name must not be reported as omitted");

    let staged_tree =
        cap_std::fs::Dir::open_ambient_dir(staged.root().as_std_path(), ambient_authority())
            .expect("the staged tree");
    assert_eq!(staged_tree.read(name).expect("the staged file"), b"bytes");
}
