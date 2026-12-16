//! Staging tests: real rsync, real Git, and scripted argument checks.

use camino::Utf8Path;

use super::{git, init_repo, read, syncer, temp_dir, utf8, write};
use crate::{
    provenance::{
        EntryKind,
        ProvenanceError,
        SourceInput,
        digest_tree,
        stage_ref,
        stage_working_tree,
    },
    sync::{ProcessCommandRunner, Syncer},
    test_support::ScriptedRunner,
};

/// The staged root is a child of a private parent that keeps its mode.
///
/// Rsync archive mode applies the source root's permissions to its destination
/// directory, so a `0755` project staged directly into a `0700` directory would
/// expose the copied files under `/tmp` on a multi-user machine.
#[cfg(unix)]
#[test]
fn a_staged_tree_keeps_its_private_parent() {
    let source = temp_dir();
    write(source.path(), "keep.txt", "keep");
    super::set_root_mode(source.path(), 0o755);

    let staged = stage_working_tree(&utf8(&source), &syncer()).expect("the tree should stage");

    assert_private_parent(staged.root());
    assert_eq!(read(staged.root().as_std_path(), "keep.txt"), "keep");
}

/// Asserts the staged root sits under an owner-only parent and carries the
/// source's mode, so the privacy boundary survives archive-mode copying.
#[cfg(unix)]
fn assert_private_parent(root: &camino::Utf8Path) {
    let parent = root.parent().expect("the staged root's parent");
    assert_eq!(super::mode_of(parent), 0o700, "the parent stays private");
    assert_eq!(root.file_name(), Some("source"));
    assert_eq!(super::mode_of(root), 0o755);
}

#[test]
fn working_tree_staging_applies_the_run_s_filters() {
    let source = temp_dir();
    write(source.path(), ".git/config", "not transferred");
    write(source.path(), ".gitignore", "ignored.log\n");
    write(source.path(), "keep.txt", "keep");
    write(source.path(), "ignored.log", "drop");
    write(source.path(), "src/main.rs", "fn main() {}");
    let source_path = utf8(&source);

    let staged = stage_working_tree(&source_path, &syncer()).expect("the tree should stage");

    assert_eq!(read(staged.root().as_std_path(), "keep.txt"), "keep");
    assert_eq!(
        read(staged.root().as_std_path(), "src/main.rs"),
        "fn main() {}"
    );
    assert!(
        !staged.root().join("ignored.log").exists(),
        "the .gitignore filter must apply"
    );
    assert!(
        !staged.root().join(".git").exists(),
        ".git must never be staged"
    );

    let digest = digest_tree(staged.root()).expect("the staged tree should digest");
    assert_eq!(staged.identity().tree_digest, digest.digest);
    assert_eq!(staged.identity().file_count, digest.file_count);
    assert!(matches!(
        staged.identity().input,
        SourceInput::WorkingTree { .. }
    ));
    assert!(staged.identity().git.is_none());
    assert!(
        staged
            .identity()
            .git_unavailable_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("did not succeed"))
    );
}

#[test]
fn working_tree_staging_records_git_identity_from_the_original() {
    let source = temp_dir();
    let source_path = utf8(&source);
    let commit = init_repo(&source_path, &[("tracked.txt", "one")]);

    let staged = stage_working_tree(&source_path, &syncer()).expect("the tree should stage");
    let identity = staged.identity();

    assert_eq!(identity.commit.as_deref(), Some(commit.as_str()));
    let git = identity.git.as_ref().expect("the Git identity");
    assert_eq!(git.commit, commit);
    assert!(!git.dirty);
    assert_eq!(git.repository_root, ".");
}

#[test]
fn staging_a_missing_working_tree_fails_without_creating_a_record() {
    let path = Utf8Path::new("/definitely/not/a/mriya/source");

    let result = stage_working_tree(path, &syncer());

    assert!(matches!(result, Err(ProvenanceError::MissingSource { .. })));
}

#[test]
fn a_ref_can_be_materialized_without_touching_the_working_tree() {
    let repo = temp_dir();
    let repo_path = utf8(&repo);
    let first = init_repo(&repo_path, &[("value.txt", "one")]);
    write(repo.path(), "value.txt", "two");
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
            "second",
        ],
    );
    let second = git(&repo_path, &["rev-parse", "HEAD"]);

    let staged_first = stage_ref(&repo_path, &first, &ProcessCommandRunner)
        .expect("the first commit should materialize");
    let staged_second = stage_ref(&repo_path, &second, &ProcessCommandRunner)
        .expect("the second commit should materialize");

    assert_eq!(read(staged_first.root().as_std_path(), "value.txt"), "one");
    assert_eq!(read(staged_second.root().as_std_path(), "value.txt"), "two");
    assert_ne!(
        staged_first.identity().tree_digest,
        staged_second.identity().tree_digest
    );
    assert!(matches!(
        staged_first.identity().input,
        SourceInput::Ref { .. }
    ));
    assert_eq!(
        staged_first.identity().commit.as_deref(),
        Some(first.as_str())
    );
    assert_eq!(read(repo.path(), "value.txt"), "two");
}

#[test]
fn the_same_ref_stages_to_the_same_digest() {
    let repo = temp_dir();
    let repo_path = utf8(&repo);
    init_repo(&repo_path, &[("value.txt", "one")]);

    let first = stage_ref(&repo_path, "HEAD", &ProcessCommandRunner).expect("the first staging");
    let second = stage_ref(&repo_path, "HEAD", &ProcessCommandRunner).expect("the second staging");

    assert_eq!(first.identity().tree_digest, second.identity().tree_digest);
}

#[test]
fn an_option_like_ref_is_rejected_before_git_sees_it() {
    let repo = temp_dir();
    let repo_path = utf8(&repo);
    init_repo(&repo_path, &[("value.txt", "one")]);

    let result = stage_ref(&repo_path, "--upload-pack=evil", &ProcessCommandRunner);

    assert!(matches!(result, Err(ProvenanceError::RefRejected { .. })));
}

#[test]
fn a_commit_with_gitlinks_is_refused() {
    let repo = temp_dir();
    let repo_path = utf8(&repo);
    let commit = init_repo(&repo_path, &[("value.txt", "one")]);
    // A gitlink without a .gitmodules file is still a submodule entry.
    git(
        &repo_path,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{commit},sub"),
        ],
    );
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
            "gitlink",
        ],
    );

    let result = stage_ref(&repo_path, "HEAD", &ProcessCommandRunner);

    assert!(matches!(result, Err(ProvenanceError::Submodules { .. })));
}

#[test]
fn an_unknown_ref_is_reported_by_name() {
    let repo = temp_dir();
    let repo_path = utf8(&repo);
    init_repo(&repo_path, &[("value.txt", "one")]);

    let result = stage_ref(&repo_path, "no-such-ref", &ProcessCommandRunner);

    assert!(matches!(result, Err(ProvenanceError::RefNotFound { .. })));
}

#[test]
fn a_missing_repository_is_reported_as_a_missing_source() {
    let result = stage_ref(
        Utf8Path::new("/definitely/not/a/mriya/repository"),
        "HEAD",
        &ProcessCommandRunner,
    );

    assert!(matches!(result, Err(ProvenanceError::MissingSource { .. })));
}

#[test]
fn the_archive_tools_receive_escaped_argument_vectors() {
    let repo = temp_dir();
    let repo_path = utf8(&repo);
    let runner = ScriptedRunner::new();
    runner.push_output(Some(0), repo_path.as_str(), "");
    runner.push_output(Some(0), "abc123\n", "");
    runner.push_output(Some(0), "", "");
    runner.push_output(Some(0), "", "");
    runner.push_output(Some(0), "", "");

    let staged = stage_ref(&repo_path, "HEAD", &runner).expect("the scripted staging");

    assert!(staged.identity().tree_digest.starts_with("sha256:"));
    let invocations = runner.invocations();
    assert_eq!(invocations.len(), 5);
    let programs = invocations
        .iter()
        .map(|invocation| invocation.program.as_str())
        .collect::<Vec<_>>();
    assert_eq!(programs, vec!["git", "git", "git", "git", "tar"]);
    let archive = invocations.get(3).expect("the archive invocation");
    assert!(
        archive
            .args
            .iter()
            .any(|arg| arg.to_str() == Some("--format=tar")),
        "archive semantics are explicit"
    );
    let extract = invocations.get(4).expect("the extraction invocation");
    assert!(extract.args.iter().any(|arg| arg.to_str() == Some("-xf")));
    assert!(
        staged
            .identity()
            .git_unavailable_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("committed ref"))
    );
}

#[test]
fn a_ref_staging_scripted_failure_does_not_leave_a_record() {
    let repo = temp_dir();
    let repo_path = utf8(&repo);
    let runner = ScriptedRunner::new();
    // The staging-directory probe succeeds; the commit lookup fails.
    runner.push_output(Some(0), repo_path.as_str(), "");
    runner.push_output(Some(1), "", "unknown revision");

    let result = stage_ref(&repo_path, "HEAD", &runner);

    assert!(
        matches!(result, Err(ProvenanceError::RefNotFound { .. })),
        "a failed ref lookup must be reported as a missing ref: {result:?}"
    );
}

#[test]
fn a_ref_stages_a_committed_ignored_file() {
    let repo = temp_dir();
    let repo_path = utf8(&repo);
    write(repo.path(), ".gitignore", "generated.txt\n");
    write(
        repo.path(),
        "generated.txt",
        "committed despite the ignore rule",
    );
    write(repo.path(), "kept.txt", "kept");
    git(&repo_path, &["init", "-q"]);
    git(&repo_path, &["add", "-f", "generated.txt"]);
    git(&repo_path, &["add", ".gitignore", "kept.txt"]);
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
            "ignored fixture",
        ],
    );

    let staged = stage_ref(&repo_path, "HEAD", &ProcessCommandRunner).expect("the staging");
    let generated = staged.root().join("generated.txt");

    assert_eq!(
        super::read_absolute(&generated),
        "committed despite the ignore rule"
    );
    assert!(matches!(
        digest_tree(staged.root())
            .expect("the tree should digest")
            .entries
            .iter()
            .find(|entry| entry.path == "kept.txt")
            .map(|entry| entry.kind),
        Some(EntryKind::File)
    ));
}

#[test]
fn staging_rejects_an_identity_change() {
    let source = temp_dir();
    let source_path = utf8(&source);
    let runner = ScriptedRunner::new();
    // The probe before the copy.
    runner.push_output(Some(0), "abc123\n", "");
    runner.push_output(Some(0), "", "");
    runner.push_output(Some(0), "abc123\n", "");
    runner.push_output(Some(0), "", "");
    // The rsync copy.
    runner.push_success();
    // The probe after the copy.
    runner.push_output(Some(0), "def456\n", "");
    runner.push_output(Some(0), "", "");
    runner.push_output(Some(0), "def456\n", "");
    runner.push_output(Some(0), "", "");
    let syncer = Syncer::new(super::sync_config(), runner).expect("the syncer configuration");

    let result = stage_working_tree(&source_path, &syncer);

    assert!(matches!(result, Err(ProvenanceError::SourceChanged { .. })));
}

#[test]
fn an_export_ignored_committed_path_is_refused_rather_than_silently_omitted() {
    let repo = temp_dir();
    let repo_path = utf8(&repo);
    init_repo(
        &repo_path,
        &[
            (".gitattributes", "secret.txt export-ignore\n"),
            ("secret.txt", "committed but archive-ignored"),
            ("kept.txt", "kept"),
        ],
    );

    let result = stage_ref(&repo_path, "HEAD", &ProcessCommandRunner);

    match result {
        Err(ProvenanceError::Archive { message, .. }) => {
            assert!(message.contains("secret.txt"), "{message}");
        }
        other => panic!("expected an archive omission error, got {other:?}"),
    }
}

#[test]
fn a_ref_from_a_subdirectory_is_materialized_from_the_repository_root() {
    let repo = temp_dir();
    let repo_path = utf8(&repo);
    init_repo(
        &repo_path,
        &[("root.txt", "root"), ("sub/inner.txt", "inner")],
    );

    let staged = stage_ref(&repo_path.join("sub"), "HEAD", &ProcessCommandRunner)
        .expect("the ref should stage from the root");

    assert_eq!(read(staged.root().as_std_path(), "root.txt"), "root");
    assert_eq!(read(staged.root().as_std_path(), "sub/inner.txt"), "inner");
}
