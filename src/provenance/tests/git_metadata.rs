//! Git metadata exclusion during staging and exact transfer.
//!
//! A recorded digest must describe the tree the guest sees. Two cases need
//! real rsync and real Git to prove: a linked worktree carries a `.git` file
//! rather than a directory, and an exact transfer must delete excluded `.git`
//! metadata that was already at the destination.

use camino::Utf8PathBuf;
use mockable::DefaultEnv;

use super::{git, init_repo, read, syncer, temp_dir, utf8, write};
use crate::{
    provenance::stage_working_tree,
    sync::{ProcessCommandRunner, SyncDestination, Syncer},
    test_support::ScriptedRunner,
};

/// Builds a local destination value for an exact or ordinary sync.
fn local_destination(path: &camino::Utf8Path) -> SyncDestination {
    SyncDestination::Local {
        path: path.to_path_buf(),
    }
}

/// A syncer over the real process runner, for real rsync calls.
fn real_syncer() -> Syncer<ProcessCommandRunner> { syncer() }

/// Creates a linked worktree from a repository and returns its path.
fn linked_worktree(main: &camino::Utf8Path) -> (tempfile::TempDir, Utf8PathBuf) {
    let parent = temp_dir();
    let linked = utf8(&parent).join("linked");
    git(
        main,
        &["worktree", "add", "--detach", linked.as_str(), "HEAD"],
    );
    (parent, linked)
}

#[test]
fn a_linked_worktree_git_file_is_not_staged() {
    let repository = temp_dir();
    let repository_path = utf8(&repository);
    let commit = init_repo(&repository_path, &[("tracked.txt", "one")]);
    let (_parent, linked_path) = linked_worktree(&repository_path);
    assert!(
        linked_path.join(".git").is_file(),
        "a linked worktree has a .git file, not a directory"
    );

    let staged = stage_working_tree(&linked_path, &real_syncer()).expect("the linked tree stages");

    assert!(
        !staged.root().join(".git").exists(),
        "the linked worktree's .git file must not be staged"
    );
    assert_eq!(read(staged.root().as_std_path(), "tracked.txt"), "one");
    assert_eq!(staged.identity().commit.as_deref(), Some(commit.as_str()));
}

#[test]
fn an_exact_transfer_removes_preexisting_destination_git_metadata() {
    let source = temp_dir();
    write(source.path(), "keep.txt", "keep");
    // The source also carries .git metadata that must never reach the guest.
    write(source.path(), ".git/config", "local git metadata");
    let destination = temp_dir();
    write(destination.path(), ".git/HEAD", "old git metadata");
    write(destination.path(), "sub/.git", "linked git metadata");
    write(destination.path(), "stale.txt", "remove me");
    let source_path = utf8(&source);
    let destination_path = utf8(&destination);

    real_syncer()
        .sync_exact_with_env(
            &source_path,
            &local_destination(&destination_path),
            &DefaultEnv,
        )
        .expect("the exact transfer should succeed");

    assert_eq!(read(destination.path(), "keep.txt"), "keep");
    assert!(
        !destination.path().join(".git").exists(),
        "a pre-existing destination .git directory must be deleted"
    );
    assert!(
        !destination.path().join("sub").join(".git").exists(),
        "a pre-existing nested .git file must be deleted"
    );
    assert!(
        !destination.path().join("stale.txt").exists(),
        "ordinary destination extras are still pruned"
    );
}

#[test]
fn an_ordinary_sync_keeps_its_destination_git_policy() {
    let source = temp_dir();
    write(source.path(), "keep.txt", "keep");
    write(source.path(), ".git/config", "source git metadata");
    let destination = temp_dir();
    write(destination.path(), ".git/HEAD", "preserved git metadata");
    write(destination.path(), "stale.txt", "remove me");
    let source_path = utf8(&source);
    let destination_path = utf8(&destination);

    real_syncer()
        .sync_with_env(
            &source_path,
            &local_destination(&destination_path),
            &DefaultEnv,
        )
        .expect("the ordinary sync should succeed");

    assert_eq!(
        read(destination.path(), ".git/HEAD"),
        "preserved git metadata",
        "an ordinary sync protects destination .git metadata"
    );
    assert_eq!(read(destination.path(), "keep.txt"), "keep");
    assert!(!destination.path().join("stale.txt").exists());
}

#[test]
fn an_ordinary_sync_does_not_transfer_a_source_git_file() {
    let source = temp_dir();
    write(source.path(), "keep.txt", "keep");
    write(source.path(), ".git", "gitdir: /somewhere/else");
    let destination = temp_dir();
    let source_path = utf8(&source);
    let destination_path = utf8(&destination);

    real_syncer()
        .sync_with_env(
            &source_path,
            &local_destination(&destination_path),
            &DefaultEnv,
        )
        .expect("the ordinary sync should succeed");

    assert_eq!(read(destination.path(), "keep.txt"), "keep");
    assert!(
        !destination.path().join(".git").exists(),
        "a source .git file must be excluded by the ordinary sync too"
    );
}

#[test]
fn an_exact_transfer_removes_a_destination_git_file() {
    let source = temp_dir();
    write(source.path(), "keep.txt", "keep");
    let destination = temp_dir();
    write(destination.path(), ".git", "gitdir: /somewhere/else");
    let source_path = utf8(&source);
    let destination_path = utf8(&destination);

    real_syncer()
        .sync_exact_with_env(
            &source_path,
            &local_destination(&destination_path),
            &DefaultEnv,
        )
        .expect("the exact transfer should succeed");

    assert!(
        !destination.path().join(".git").exists(),
        "an exact transfer removes a pre-existing .git file"
    );
    assert_eq!(read(destination.path(), "keep.txt"), "keep");
}

/// A scripted runner proves the exact argument list without touching the disk.
#[test]
fn the_exact_transfer_asks_rsync_to_delete_excluded_git_metadata() {
    let base = super::sync_config();
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(base, runner.clone()).expect("the syncer configuration");
    let source = temp_dir();
    let destination = temp_dir();
    let source_path = utf8(&source);
    let destination_path = utf8(&destination);

    syncer
        .sync_exact_with_env(
            &source_path,
            &local_destination(&destination_path),
            &DefaultEnv,
        )
        .expect("the scripted exact transfer succeeds");

    let invocation = runner
        .invocations()
        .into_iter()
        .next()
        .expect("one rsync call");
    let args = invocation.args;
    assert!(args.iter().any(|arg| arg == "--checksum"));
    assert!(
        args.iter().any(|arg| arg == "--delete-excluded"),
        "an exact transfer must delete excluded destination metadata: {args:?}"
    );
    let exclude_position = args
        .iter()
        .position(|arg| arg == "--exclude")
        .expect("--exclude is present");
    assert_eq!(
        args.get(exclude_position + 1)
            .map(|arg| arg.to_string_lossy().into_owned()),
        Some(String::from(".git")),
        "the exclude pattern must match a .git file as well as a directory: {args:?}"
    );
}
