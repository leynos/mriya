//! Git provenance tests.
//!
//! These unit tests exercise `src/provenance/git.rs` against temporary Git
//! repositories using the real process runner. They verify the commit, dirty
//! state and identity facts recorded in a manifest, including a missing
//! repository and an unreadable working tree.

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

/// A scripted probe that cannot produce Git facts, and why.
struct UnreadableProbe {
    /// Responses the runner returns, in call order.
    outputs: Vec<(i32, &'static str, &'static str)>,
    /// Whether the first call fails to start at all.
    fail_spawn: bool,
    /// Text the recorded reason must contain.
    expected: &'static str,
}

#[rstest::rstest]
#[case::git_cannot_start(UnreadableProbe {
    outputs: Vec::new(),
    fail_spawn: true,
    expected: "could not start",
})]
#[case::status_fails(UnreadableProbe {
    outputs: vec![(0, "abc123\n", ""), (1, "", "status unavailable")],
    fail_spawn: false,
    expected: "status",
})]
#[case::head_moves_while_status_reads(UnreadableProbe {
    outputs: vec![(0, "abc123\n", ""), (0, "", ""), (0, "def456\n", "")],
    fail_spawn: false,
    expected: "HEAD changed",
})]
fn an_unreadable_probe_records_the_reason(#[case] case: UnreadableProbe) {
    let dir = temp_dir();
    let path = utf8(&dir);
    let runner = ScriptedRunner::new();
    if case.fail_spawn {
        runner.fail_next_spawn("git", "no such program");
    }
    for (code, stdout, stderr) in &case.outputs {
        runner.push_output(Some(*code), *stdout, *stderr);
    }

    let probe = probe_git_identity(&runner, &path);

    assert!(
        probe.identity.is_none(),
        "a failed probe must not report facts it could not read"
    );
    let reason = probe
        .unavailable_reason
        .expect("the probe should explain the failure");
    assert!(reason.contains(case.expected), "{reason}");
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

#[test]
fn a_rename_record_contributes_both_paths() {
    let dir = temp_dir();
    let path = utf8(&dir);
    let runner = ScriptedRunner::new();
    runner.push_output(Some(0), "abc123\n", "");
    runner.push_output(Some(0), "R  old.txt\0new.txt\0?? extra.txt\0", "");
    runner.push_output(Some(0), "abc123\n", "");
    runner.push_output(Some(0), "", "");

    let probe = probe_git_identity(&runner, &path);
    let identity = probe.identity.expect("the scripted probe should succeed");

    assert_eq!(identity.dirty_count, 3);
    for expected in ["old.txt", "new.txt", "extra.txt"] {
        assert!(
            identity.dirty_paths.iter().any(|dirty| dirty == expected),
            "missing {expected}: {:?}",
            identity.dirty_paths
        );
    }
}

#[rstest::rstest]
#[case::non_utf8_path(&[(0, "abc123\n", ""), (0, " M bad-\u{FFFD}.txt\0", "")], "not valid UTF-8")]
#[case::empty_head(&[(0, "\n", "")], "returned nothing")]
fn an_unusable_probe_reports_why(#[case] responses: &[(i32, &str, &str)], #[case] fragment: &str) {
    let dir = temp_dir();
    let path = utf8(&dir);
    let runner = ScriptedRunner::new();
    for (code, stdout, stderr) in responses {
        runner.push_output(Some(*code), *stdout, *stderr);
    }

    let probe = probe_git_identity(&runner, &path);

    assert!(probe.identity.is_none());
    let reason = probe
        .unavailable_reason
        .expect("the probe should explain the rejection");
    assert!(reason.contains(fragment), "{reason}");
}

#[test]
fn a_ref_resolves_to_its_full_commit() {
    let dir = temp_dir();
    let path = utf8(&dir);
    let runner = ScriptedRunner::new();
    runner.push_output(Some(0), "abc123\n", "");

    let commit = crate::provenance::git::resolve_commit(&runner, &path, "HEAD")
        .expect("the ref should resolve");

    assert_eq!(commit, "abc123");
}

#[rstest::rstest]
#[case::empty_output(0, "\n", "")]
#[case::failed_lookup(1, "", "unknown revision")]
fn an_unusable_ref_resolution_is_reported_as_missing(
    #[case] code: i32,
    #[case] stdout: &str,
    #[case] stderr: &str,
) {
    let dir = temp_dir();
    let path = utf8(&dir);
    let runner = ScriptedRunner::new();
    runner.push_output(Some(code), stdout, stderr);

    let err = crate::provenance::git::resolve_commit(&runner, &path, "no-such-ref")
        .expect_err("an unusable resolution must fail");

    assert!(
        matches!(err, crate::provenance::ProvenanceError::RefNotFound { .. }),
        "{err:?}"
    );
}
