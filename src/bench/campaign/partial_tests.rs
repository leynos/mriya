//! Tests for partial-failure construction and post-workload tree verification.

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs_utf8::Dir};

use super::{PartialInputs, measured_failure, verify_tree};
use crate::bench::{
    campaign::{PlannedAttempt, tree_pin::tree_pin},
    record::{RunOutcome, TreePin},
};

/// Runs git in `directory`, failing when it exits non-zero.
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

/// Builds a temporary Git repository and returns its path and capability handle.
fn repository() -> Result<(tempfile::TempDir, Utf8PathBuf, Dir), String> {
    let temporary = tempfile::tempdir().map_err(|error| error.to_string())?;
    let directory = Utf8PathBuf::from_path_buf(temporary.path().to_path_buf())
        .map_err(|path| path.display().to_string())?;
    let handle = Dir::open_ambient_dir(&directory, ambient_authority())
        .map_err(|error| error.to_string())?;
    handle
        .write("README.md", "hello")
        .map_err(|error| error.to_string())?;
    git(&directory, &["init", "-q"]);
    git(&directory, &["add", "."]);
    git(&directory, &["commit", "-q", "-m", "initial"]);
    Ok((temporary, directory, handle))
}

/// The planned attempt shared by the partial tests.
fn attempt() -> PlannedAttempt {
    PlannedAttempt {
        workload_id: String::from("cold-build"),
        repetition: 1,
        role: crate::bench::record::RunRole::Timed,
        provider: String::from("scaleway"),
        product: String::from("DEV1-S"),
        planned_lifetime_nanos: 60_000_000_000,
        estimated_micros: 1,
    }
}

/// A placeholder pin for tests that do not verify a tree.
fn placeholder_tree() -> TreePin {
    TreePin {
        remote: String::new(),
        commit: String::from("abc"),
        tree_digest: String::from("def"),
        dirty: false,
        size_bytes: 1,
        file_count: 1,
    }
}

#[test]
fn measured_failure_carries_the_partial_record_and_resources() {
    let attempt = attempt();
    let source = Utf8PathBuf::from("/tmp/mriya-partial-source");
    let tree = placeholder_tree();
    let failure = measured_failure(
        PartialInputs {
            campaign_id: "campaign",
            run_id: "run-1",
            attempt: &attempt,
            location: "fr-par-1",
            total_nanos: 42,
            outcome: RunOutcome::Completed {
                exit_code: 0,
                correctness_passed: true,
            },
            observations: &[],
            reason: String::from("teardown failed"),
            source: &source,
            rsync_bin: "rsync",
            tree: &tree,
        },
        vec![String::from("srv-1")],
        true,
    );

    assert_eq!(failure.reason, "teardown failed");
    assert_eq!(failure.resource_ids, vec![String::from("srv-1")]);
    assert!(failure.allocation_uncertain);
    let partial = failure.partial.expect("partial record");
    assert_eq!(partial.run_id, "run-1");
    assert_eq!(partial.total_nanos, 42);
    assert_eq!(partial.reason, "teardown failed");
    assert!(!partial.cleanup_verified);
}

#[test]
fn verify_tree_accepts_an_unchanged_workspace() -> Result<(), String> {
    let (_temporary, directory, _handle) = repository()?;
    let tree = tree_pin(&directory, "rsync")?;
    let attempt = attempt();

    verify_tree(
        PartialInputs {
            campaign_id: "campaign",
            run_id: "run-1",
            attempt: &attempt,
            location: "fr-par-1",
            total_nanos: 1,
            outcome: RunOutcome::Completed {
                exit_code: 0,
                correctness_passed: true,
            },
            observations: &[],
            reason: String::from("tree changed"),
            source: &directory,
            rsync_bin: "rsync",
            tree: &tree,
        },
        vec![String::from("srv-1")],
        false,
    )
    .map_err(|failure| failure.reason)
}

#[test]
fn verify_tree_reports_a_changed_workspace() {
    let (_temporary, directory, handle) = repository().expect("the temporary repository builds");
    let tree = tree_pin(&directory, "rsync").expect("the initial tree pins");
    handle
        .write("README.md", "changed")
        .expect("the changed README writes");
    let attempt = attempt();

    let failure = verify_tree(
        PartialInputs {
            campaign_id: "campaign",
            run_id: "run-1",
            attempt: &attempt,
            location: "fr-par-1",
            total_nanos: 1,
            outcome: RunOutcome::Completed {
                exit_code: 0,
                correctness_passed: true,
            },
            observations: &[],
            reason: String::from("the working tree changed"),
            source: &directory,
            rsync_bin: "rsync",
            tree: &tree,
        },
        vec![String::from("srv-1")],
        false,
    )
    .expect_err("a changed tree must fail verification");

    assert_eq!(failure.reason, "the working tree changed");
    assert_eq!(failure.resource_ids, vec![String::from("srv-1")]);
    assert!(!failure.allocation_uncertain);
    let partial = failure.partial.expect("partial record");
    assert_eq!(partial.reason, "the working tree changed");
}

#[test]
fn verify_tree_reports_an_unreadable_workspace_as_uncertain() {
    let (_temporary, directory, _handle) = repository().expect("the temporary repository builds");
    let tree = tree_pin(&directory, "rsync").expect("the initial tree pins");
    let attempt = attempt();

    let failure = verify_tree(
        PartialInputs {
            campaign_id: "campaign",
            run_id: "run-1",
            attempt: &attempt,
            location: "fr-par-1",
            total_nanos: 1,
            outcome: RunOutcome::Completed {
                exit_code: 0,
                correctness_passed: true,
            },
            observations: &[],
            reason: String::from("unused"),
            source: &directory,
            rsync_bin: "/nonexistent/mriya-rsync-binary",
            tree: &tree,
        },
        vec![String::from("srv-1")],
        false,
    )
    .expect_err("an unreadable tree must fail verification");

    assert!(
        failure
            .reason
            .contains("could not be re-pinned after the workload"),
        "{}",
        failure.reason
    );
    assert!(failure.allocation_uncertain);
    let partial = failure.partial.expect("partial record");
    assert_eq!(partial.reason, failure.reason);
}
