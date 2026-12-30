//! Tests for partial-failure construction and post-workload tree verification.

use anyhow::{Result, ensure};
use camino::Utf8PathBuf;
use rstest::rstest;

use super::{PartialInputs, measured_failure, verify_tree};
use crate::bench::{
    campaign::{
        PlannedAttempt,
        test_repository::{TestRepository, repository},
        tree_pin::tree_pin,
    },
    record::{RunOutcome, TreePin},
};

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

#[rstest]
fn verify_tree_accepts_an_unchanged_workspace(
    #[from(repository)] repository_result: std::result::Result<TestRepository, String>,
) -> Result<()> {
    let repository = repository_result.map_err(anyhow::Error::msg)?;
    let directory = repository.path();
    let tree = tree_pin(directory, "rsync").map_err(anyhow::Error::msg)?;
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
            source: directory,
            rsync_bin: "rsync",
            tree: &tree,
        },
        vec![String::from("srv-1")],
        false,
    )
    .map_err(|failure| anyhow::Error::msg(failure.reason))?;
    Ok(())
}

#[rstest]
fn verify_tree_reports_a_changed_workspace(
    #[from(repository)] repository_result: std::result::Result<TestRepository, String>,
) -> Result<()> {
    let repository = repository_result.map_err(anyhow::Error::msg)?;
    let directory = repository.path();
    let tree = tree_pin(directory, "rsync").map_err(anyhow::Error::msg)?;
    repository
        .dir()
        .write("README.md", "changed")
        .map_err(|error| anyhow::Error::msg(error.to_string()))?;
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
            source: directory,
            rsync_bin: "rsync",
            tree: &tree,
        },
        vec![String::from("srv-1")],
        false,
    )
    .expect_err("a changed tree must fail verification");

    ensure!(failure.reason == "the working tree changed", "{failure:?}");
    ensure!(failure.resource_ids == vec![String::from("srv-1")]);
    ensure!(!failure.allocation_uncertain);
    let partial = failure.partial.expect("partial record");
    ensure!(partial.reason == "the working tree changed");
    Ok(())
}

#[rstest]
fn verify_tree_reports_an_unreadable_workspace_as_uncertain(
    #[from(repository)] repository_result: std::result::Result<TestRepository, String>,
) -> Result<()> {
    let repository = repository_result.map_err(anyhow::Error::msg)?;
    let directory = repository.path();
    let tree = tree_pin(directory, "rsync").map_err(anyhow::Error::msg)?;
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
            source: directory,
            rsync_bin: "/nonexistent/mriya-rsync-binary",
            tree: &tree,
        },
        vec![String::from("srv-1")],
        false,
    )
    .expect_err("an unreadable tree must fail verification");

    ensure!(
        failure
            .reason
            .contains("could not be re-pinned after the workload"),
        "{}",
        failure.reason
    );
    ensure!(failure.allocation_uncertain);
    let partial = failure.partial.expect("partial record");
    ensure!(partial.reason == failure.reason);
    Ok(())
}
