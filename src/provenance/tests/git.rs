//! Git provenance tests.

use super::{init_repo, temp_dir, utf8, write};
use crate::{
    provenance::probe_git_identity,
    sync::ProcessCommandRunner,
    test_support::ScriptedRunner,
};

#[test]
fn the_probe_passes_the_directory_with_git_dash_c() {
    let dir = temp_dir();
    let path = utf8(&dir);
    let runner = ScriptedRunner::new();
    runner.push_output(Some(0), "abc123\n", "");
    runner.push_output(Some(0), "", "");
    runner.push_output(Some(0), "abc123\n", "");
    runner.push_output(Some(0), "", "");

    let probe = probe_git_identity(&runner, &path);
    let identity = probe.identity.expect("the scripted probe should succeed");

    assert_eq!(identity.commit, "abc123");
    assert!(!identity.dirty);
    let invocations = runner.invocations();
    let first = invocations.first().expect("the first invocation");
    assert_eq!(first.program, "git");
    assert_eq!(
        first.args.first().and_then(|arg| arg.to_str()),
        Some("-C"),
        "the directory must be passed as -C, not by changing the process directory"
    );
    assert_eq!(
        first.args.get(1).and_then(|arg| arg.to_str()),
        Some(path.as_str())
    );
}

#[test]
fn a_probe_that_cannot_start_git_records_a_reason() {
    let dir = temp_dir();
    let path = utf8(&dir);
    let runner = ScriptedRunner::new();
    runner.fail_next_spawn("git", "no such program");

    let probe = probe_git_identity(&runner, &path);

    assert!(probe.identity.is_none());
    let reason = probe
        .unavailable_reason
        .expect("the probe should explain the failure");
    assert!(reason.contains("could not start"), "{reason}");
}

#[test]
fn a_git_status_failure_does_not_claim_a_clean_tree() {
    let dir = temp_dir();
    let path = utf8(&dir);
    let runner = ScriptedRunner::new();
    runner.push_output(Some(0), "abc123\n", "");
    runner.push_output(Some(1), "", "status unavailable");

    let probe = probe_git_identity(&runner, &path);

    assert!(probe.identity.is_none());
    let reason = probe
        .unavailable_reason
        .expect("the probe should explain the failure");
    assert!(reason.contains("status"), "{reason}");
}

#[test]
fn a_real_repository_reports_commit_dirty_paths_and_root() {
    let dir = temp_dir();
    let path = utf8(&dir);
    let commit = init_repo(&path, &[("tracked.txt", "one")]);
    write(dir.path(), "tracked.txt", "changed");
    write(dir.path(), "untracked.txt", "new");

    let probe = probe_git_identity(&ProcessCommandRunner, &path);
    let identity = probe.identity.expect("the repository probe should succeed");

    assert_eq!(identity.commit, commit);
    assert!(identity.dirty);
    assert_eq!(identity.dirty_count, 2);
    assert!(
        identity
            .dirty_paths
            .iter()
            .any(|dirty| dirty == "tracked.txt")
    );
    assert!(
        identity
            .dirty_paths
            .iter()
            .any(|dirty| dirty == "untracked.txt")
    );
    assert_eq!(identity.repository_root, ".");
}

#[test]
fn a_source_inside_a_repository_records_the_root_relatively() {
    let dir = temp_dir();
    let path = utf8(&dir);
    init_repo(&path, &[("tracked.txt", "one")]);
    let nested = path.join("nested");
    write(path.as_std_path(), "nested/inner.txt", "inner");

    let probe = probe_git_identity(&ProcessCommandRunner, &nested);
    let identity = probe.identity.expect("the nested probe should succeed");

    assert_eq!(identity.repository_root, "..");
}

#[test]
fn a_directory_outside_a_repository_records_git_as_absent() {
    let dir = temp_dir();
    let path = utf8(&dir);

    let probe = probe_git_identity(&ProcessCommandRunner, &path);

    assert!(probe.identity.is_none());
    let reason = probe
        .unavailable_reason
        .expect("the probe should explain the failure");
    assert!(reason.contains("did not succeed"), "{reason}");
}

#[test]
fn a_head_that_changes_during_the_status_read_is_rejected() {
    let dir = temp_dir();
    let path = utf8(&dir);
    let runner = ScriptedRunner::new();
    runner.push_output(Some(0), "abc123\n", "");
    runner.push_output(Some(0), "", "");
    runner.push_output(Some(0), "def456\n", "");

    let probe = probe_git_identity(&runner, &path);

    assert!(probe.identity.is_none());
    let reason = probe
        .unavailable_reason
        .expect("the probe should explain the mismatch");
    assert!(reason.contains("HEAD changed"), "{reason}");
}

#[test]
fn an_untracked_name_containing_an_arrow_is_recorded_whole() {
    let dir = temp_dir();
    let path = utf8(&dir);
    init_repo(&path, &[("tracked.txt", "one")]);
    write(dir.path(), "old -> new.txt", "untracked");

    let probe = probe_git_identity(&ProcessCommandRunner, &path);
    let identity = probe.identity.expect("the repository probe should succeed");

    assert!(
        identity
            .dirty_paths
            .iter()
            .any(|dirty| dirty == "old -> new.txt"),
        "{:?}",
        identity.dirty_paths
    );
}
