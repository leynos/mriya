//! Ref materialization checks for submodule declarations and archive transforms.

use super::{git, init_repo, read, temp_dir, utf8};
use crate::{
    provenance::{ProvenanceError, stage_ref},
    sync::ProcessCommandRunner,
};

#[test]
fn a_commit_with_gitmodules_but_no_gitlink_is_refused() {
    let repo = temp_dir();
    let repo_path = utf8(&repo);
    init_repo(
        &repo_path,
        &[
            (
                ".gitmodules",
                "[submodule \"missing\"]\n\tpath = missing\n\turl = example\n",
            ),
            ("value.txt", "one"),
        ],
    );

    let result = stage_ref(&repo_path, "HEAD", &ProcessCommandRunner);

    assert!(
        matches!(result, Err(ProvenanceError::Submodules { .. })),
        "a committed .gitmodules path must be refused: {result:?}"
    );
}

#[test]
fn export_subst_content_is_refused_rather_than_silently_substituted() {
    let repo = temp_dir();
    let repo_path = utf8(&repo);
    init_repo(
        &repo_path,
        &[
            (".gitattributes", "version.txt export-subst\n"),
            ("version.txt", "commit=$Format:%H$\n"),
            ("kept.txt", "kept"),
        ],
    );

    let result = stage_ref(&repo_path, "HEAD", &ProcessCommandRunner);

    match result {
        Err(ProvenanceError::Archive { message, .. }) => {
            assert!(message.contains("version.txt"), "{message}");
            assert!(message.contains("altered"), "{message}");
        }
        other => panic!("expected an archive substitution error, got {other:?}"),
    }
}

#[test]
fn eol_conversion_by_git_archive_is_refused() {
    let repo = temp_dir();
    let repo_path = utf8(&repo);
    init_repo(
        &repo_path,
        &[
            (".gitattributes", "windows.txt text eol=crlf\n"),
            ("windows.txt", "one\ntwo\n"),
            ("kept.txt", "kept"),
        ],
    );

    let result = stage_ref(&repo_path, "HEAD", &ProcessCommandRunner);

    match result {
        Err(ProvenanceError::Archive { message, .. }) => {
            assert!(message.contains("windows.txt"), "{message}");
        }
        other => panic!("expected an archive eol error, got {other:?}"),
    }
}

#[test]
fn a_committed_symlink_and_binary_file_materialize_unchanged() {
    let repo = temp_dir();
    let repo_path = utf8(&repo);
    init_repo(&repo_path, &[("target.txt", "target")]);
    super::symlink(repo.path(), "link", "target.txt");
    super::write(repo.path(), "binary.dat", "with\0nul");
    git(&repo_path, &["add", "-A"]);
    git(
        &repo_path,
        &[
            "-c",
            "user.name=Provenance Test",
            "-c",
            "user.email=provenance@example.invalid",
            "commit",
            "--no-gpg-sign",
            "-q",
            "-m",
            "symlink and binary",
        ],
    );

    let staged = stage_ref(&repo_path, "HEAD", &ProcessCommandRunner)
        .expect("a symlink and binary file should verify against their blobs");

    assert_eq!(read(staged.root().as_std_path(), "target.txt"), "target");
    assert!(staged.root().join("link").is_symlink());
    assert_eq!(
        super::read_absolute(&staged.root().join("binary.dat")),
        "with\0nul"
    );
}
