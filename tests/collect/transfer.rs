//! End-to-end collection tests over the filesystem double.
//!
//! The double maps the guest workspace to a temporary directory and answers
//! the digest command and rsync with real file operations, so these tests
//! exercise the driver, command construction, digest fetch, verification and
//! retry policy against real bytes without a paid VM.

use std::time::Duration;

use mriya::{
    collect::{CollectStatus, HASH_BUFFER_BYTES, VerificationStatus},
    sync::COLLECTION_COMMAND_TIMEOUT_SECONDS,
};
use rstest::rstest;

use super::fixture::{scenario, scenario_in_workspace, scenario_with_leaf, sha256_hex};

#[test]
fn a_binary_file_with_every_byte_value_arrives_intact_and_verifies() {
    let scenario = scenario(&["results"]).expect("scenario builds");
    let content: Vec<u8> = (0..=255_u8).collect();
    scenario
        .runner
        .write_file("results/data.bin", &content)
        .expect("guest file writes");

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    assert_eq!(path.status, CollectStatus::Collected, "{path:?}");
    let verification = path.verification.as_ref().expect("verification");
    assert_eq!(verification.status, VerificationStatus::Verified);
    assert_eq!(
        scenario
            .read_destination("results/data.bin")
            .expect("file reads"),
        content,
        "binary bytes must arrive unchanged"
    );
    let entry = verification.files.first().expect("one file entry");
    assert_eq!(entry.path, "results/data.bin");
    assert_eq!(entry.size_bytes, 256);
    assert_eq!(entry.sha256, sha256_hex(&content));
}

#[test]
fn a_file_larger_than_the_hash_buffer_arrives_intact_and_verifies() {
    let scenario = scenario(&["results"]).expect("scenario builds");
    let content: Vec<u8> = (0..(HASH_BUFFER_BYTES + 7_000))
        .map(|index| u8::try_from(index.rem_euclid(253)).unwrap_or(0))
        .collect();
    scenario
        .runner
        .write_file("results/large.bin", &content)
        .expect("guest file writes");

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    assert_eq!(path.status, CollectStatus::Collected, "{path:?}");
    assert_eq!(
        scenario
            .read_destination("results/large.bin")
            .expect("file reads"),
        content
    );
}

#[test]
fn difficult_file_names_arrive_intact_and_verify() {
    let scenario = scenario(&["results"]).expect("scenario builds");
    let names = [
        "with space.txt",
        "with'quote.txt",
        "with\"double.txt",
        "with\ttab.txt",
        "with\nnewline.txt",
        "-leading-dash.txt",
        "with:colon.txt",
        "sub dir/with space.bin",
    ];
    for name in names {
        scenario
            .runner
            .write_file(&format!("results/{name}"), name.as_bytes())
            .expect("guest file writes");
    }

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    assert_eq!(path.status, CollectStatus::Collected, "{path:?}");
    let verification = path.verification.as_ref().expect("verification");
    assert_eq!(
        verification.status,
        VerificationStatus::Verified,
        "{verification:?}"
    );
    assert_eq!(verification.files.len(), names.len());
    for name in names {
        assert_eq!(
            scenario
                .read_destination(&format!("results/{name}"))
                .expect("file reads"),
            name.as_bytes(),
            "file `{name}` must arrive intact"
        );
    }
}

#[rstest]
#[case::corrupted_byte("results/corrupt.bin", b"pristine bytes")]
#[case::changed_between_digest_and_transfer("results/evolving.bin", b"before")]
fn a_modified_file_is_reported_as_a_mismatch(#[case] relative: &str, #[case] content: &[u8]) {
    // The guest digest is taken before the transfer; corrupting during the
    // transfer models a byte changing between the two steps.
    let scenario = scenario(&["results"]).expect("scenario builds");
    scenario
        .runner
        .write_file(relative, content)
        .expect("guest file writes");
    scenario.runner.corrupt_on_transfer(relative);

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    assert_eq!(path.status, CollectStatus::Unverified, "{path:?}");
    let verification = path.verification.as_ref().expect("verification");
    assert_eq!(verification.status, VerificationStatus::Mismatch);
    assert_eq!(verification.differing, vec![String::from(relative)]);
    assert!(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("differ")),
        "the mismatch reason must be recorded: {:?}",
        path.last_error
    );
}

#[test]
fn a_missing_remote_path_fails_after_the_attempt_budget() {
    let scenario = scenario(&["results"]).expect("scenario builds");

    let report = scenario.collect(2);

    let path = report.paths.first().expect("one path");
    assert_eq!(path.status, CollectStatus::Failed, "{path:?}");
    assert_eq!(path.attempts, 2);
    assert!(path.verification.is_none());
    assert!(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("No such file")),
        "the missing-path error must be recorded: {:?}",
        path.last_error
    );
}

#[test]
fn a_failed_digest_command_leaves_verification_unavailable_but_transfers_the_files() {
    let scenario = scenario(&["results"]).expect("scenario builds");
    scenario
        .runner
        .write_file("results/data.bin", b"still copied")
        .expect("guest file writes");
    scenario.runner.fail_digest();

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    assert_eq!(path.status, CollectStatus::Unverified, "{path:?}");
    let verification = path.verification.as_ref().expect("verification");
    assert_eq!(verification.status, VerificationStatus::Unavailable);
    assert!(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("digest")),
        "the digest failure reason must be recorded: {:?}",
        path.last_error
    );
    assert_eq!(
        scenario
            .read_destination("results/data.bin")
            .expect("file reads"),
        b"still copied"
    );
    assert_eq!(
        verification.files.len(),
        1,
        "local files are still recorded when verification is unavailable: {verification:?}"
    );
}

#[test]
fn a_transient_transfer_failure_recovers_on_retry() {
    let scenario = scenario(&["results"]).expect("scenario builds");
    scenario
        .runner
        .write_file("results/data.bin", b"retry me")
        .expect("guest file writes");
    scenario.runner.fail_rsync_calls(1);

    let report = scenario.collect(2);

    let path = report.paths.first().expect("one path");
    assert_eq!(path.status, CollectStatus::Collected, "{path:?}");
    assert_eq!(path.attempts, 2);
    assert_eq!(
        scenario
            .read_destination("results/data.bin")
            .expect("file reads"),
        b"retry me"
    );
}

#[test]
fn two_declared_paths_are_collected_independently() {
    let scenario = scenario(&["results", "logs"]).expect("scenario builds");
    scenario
        .runner
        .write_file("results/a.bin", b"a")
        .expect("guest file writes");
    scenario
        .runner
        .write_file("logs/b.txt", b"b")
        .expect("guest file writes");

    let report = scenario.collect(1);

    assert_eq!(report.paths.len(), 2);
    for path in &report.paths {
        assert_eq!(path.status, CollectStatus::Collected, "{path:?}");
    }
    assert_eq!(
        scenario
            .read_destination("results/a.bin")
            .expect("file reads"),
        b"a"
    );
    assert_eq!(
        scenario.read_destination("logs/b.txt").expect("file reads"),
        b"b"
    );
}

#[test]
fn a_destination_path_containing_a_colon_stays_local() {
    let scenario = scenario_with_leaf(&["results"], "run:one").expect("scenario builds");
    assert!(
        scenario.request.destination().as_str().ends_with("run:one"),
        "the colon must survive canonicalization: {}",
        scenario.request.destination()
    );
    scenario
        .runner
        .write_file("results/a.txt", b"colon")
        .expect("guest file writes");

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    assert_eq!(path.status, CollectStatus::Collected, "{path:?}");
    assert_eq!(
        scenario
            .read_destination("results/a.txt")
            .expect("file reads"),
        b"colon"
    );
}

#[test]
fn a_bracketed_name_is_transferred_literally() {
    let scenario = scenario(&["results[1]"]).expect("scenario builds");
    scenario
        .runner
        .write_file("results[1]/a.txt", b"literal")
        .expect("guest file writes");
    scenario
        .runner
        .write_file("results1/a.txt", b"decoy")
        .expect("guest file writes");

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    assert_eq!(path.status, CollectStatus::Collected, "{path:?}");
    assert_eq!(
        scenario
            .read_destination("results[1]/a.txt")
            .expect("file reads"),
        b"literal"
    );
}

#[test]
fn a_declared_regular_file_is_transferred_and_verified() {
    let scenario = scenario(&["report.json"]).expect("scenario builds");
    scenario
        .runner
        .write_file("report.json", b"{\"ok\":true}")
        .expect("guest file writes");

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    assert_eq!(path.status, CollectStatus::Collected, "{path:?}");
    let verification = path.verification.as_ref().expect("verification");
    assert_eq!(verification.status, VerificationStatus::Verified);
    assert_eq!(
        scenario
            .read_destination("report.json")
            .expect("file reads"),
        b"{\"ok\":true}"
    );
}

#[test]
fn the_guest_digest_directory_is_removed_after_collection() {
    let scenario = scenario(&["results"]).expect("scenario builds");
    scenario
        .runner
        .write_file("results/a.txt", b"cleanup")
        .expect("guest file writes");

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    assert_eq!(path.status, CollectStatus::Collected, "{path:?}");
    assert_eq!(
        scenario
            .runner
            .leftover_digest_directories()
            .expect("the guest tmp tree is readable"),
        Vec::<String>::new(),
        "the per-run guest digest directory must be removed after collection"
    );
}

#[test]
fn a_workspace_with_dot_components_collects_the_declared_path() {
    let scenario =
        scenario_in_workspace(&["results"], "/tmp/./workspace").expect("scenario builds");
    scenario
        .runner
        .write_file("results/a.txt", b"dot")
        .expect("guest file writes");

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    assert_eq!(path.status, CollectStatus::Collected, "{path:?}");
    assert_eq!(
        scenario
            .read_destination("results/a.txt")
            .expect("file reads"),
        b"dot"
    );
}

/// A digest that takes longer than the old fixed command budget still
/// verifies. This test intentionally sleeps for one second past that budget.
#[test]
fn a_digest_longer_than_the_command_deadline_still_verifies() {
    let scenario = scenario(&["results"]).expect("scenario builds");
    scenario
        .runner
        .write_file("results/slow.bin", b"large")
        .expect("guest file writes");
    let delay = Duration::from_secs(u64::from(COLLECTION_COMMAND_TIMEOUT_SECONDS) + 1);
    scenario.runner.delay_digest(delay);

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    assert_eq!(
        path.status,
        CollectStatus::Collected,
        "a healthy digest longer than the fixed budget must not be stopped: {path:?}"
    );
    assert_eq!(
        scenario
            .read_destination("results/slow.bin")
            .expect("file reads"),
        b"large"
    );
}
