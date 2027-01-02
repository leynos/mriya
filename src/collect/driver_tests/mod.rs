//! Unit tests for the collection driver's retry, guest-directory and timeout
//! policy.
//!
//! These tests use the scripted runner, so they exercise the driver's command
//! sequence, retry counts and report classification without spawning rsync or
//! ssh. The filesystem-backed double in `tests/collect/` covers the transfer
//! and verification of real bytes.

use std::time::Duration;

use fixture::{fast_policy, fixture};
use rstest::rstest;

use super::{CollectStatus, CollectionPolicy, Collector, VerificationStatus};

mod fixture;
mod guest;

#[test]
fn no_declared_paths_produce_an_empty_report() {
    let fx = fixture(&[]);

    let report = Collector::new(&fx.syncer, &fx.networking, &fx.request)
        .with_policy(fast_policy(1))
        .run(&mockable::DefaultEnv);

    assert_eq!(report.paths, Vec::new());
    assert_eq!(fx.runner.invocations(), Vec::new());
}

#[test]
fn a_digest_command_failure_marks_verification_unavailable_but_keeps_the_transfer() {
    let fx = fixture(&["results"]);
    // Guest directory setup, boundary check, digest command exiting 1,
    // transfer and cleanup.
    fx.runner.push_success();
    fx.runner.push_success();
    fx.runner.push_exit_code(1);
    fx.runner.push_success();
    fx.runner.push_success();

    let report = Collector::new(&fx.syncer, &fx.networking, &fx.request)
        .with_policy(fast_policy(1))
        .run(&mockable::DefaultEnv);

    let path = report.paths.first().expect("one path report");
    assert_eq!(path.status, CollectStatus::Unverified);
    assert_eq!(path.attempts, 1);
    let verification = path.verification.as_ref().expect("verification recorded");
    assert_eq!(verification.status, VerificationStatus::Unavailable);
    assert!(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("digest command") && reason.contains('1')),
        "the digest failure reason must be reported: {:?}",
        path.last_error
    );
}

#[test]
fn a_digest_retry_succeeds_within_the_attempt_budget() {
    let fx = fixture(&["results"]);
    // Setup, boundary check, a failed digest command, then a successful
    // attempt followed by its digest fetch, the transfer and the cleanup.
    fx.runner.push_success();
    fx.runner.push_success();
    fx.runner.push_exit_code(1);
    fx.runner.push_success();
    fx.runner.push_success();
    fx.runner.push_success();
    fx.runner.push_success();

    let report = Collector::new(&fx.syncer, &fx.networking, &fx.request)
        .with_policy(fast_policy(2))
        .run(&mockable::DefaultEnv);

    let path = report.paths.first().expect("one path report");
    assert_eq!(path.attempts, 1);
    assert_eq!(
        path.verification
            .as_ref()
            .map(|verification| verification.status),
        Some(VerificationStatus::Unavailable),
        "the scripted fetch cannot provide a listing file, so verification is unavailable"
    );
    assert_eq!(
        fx.runner.invocations().len(),
        7,
        "setup, boundary check, two digest commands, one digest fetch, one transfer and cleanup: {:?}",
        fx.runner.invocations()
    );
}

#[test]
fn the_digest_command_is_quoted_and_writes_a_per_index_listing() {
    let fx = fixture(&["results dir", "other"]);
    // Setup, path 0 boundary check, digest and transfer, path 1 boundary
    // check, digest and transfer, cleanup.
    fx.runner.push_success();
    fx.runner.push_success();
    fx.runner.push_exit_code(1);
    fx.runner.push_failure(23);
    fx.runner.push_success();
    fx.runner.push_exit_code(1);
    fx.runner.push_success();
    fx.runner.push_success();

    let collector =
        Collector::new(&fx.syncer, &fx.networking, &fx.request).with_policy(fast_policy(1));
    let guest_directory = collector.guest_directory().to_owned();
    assert!(
        guest_directory.starts_with("/tmp/mriya-collect-"),
        "the guest directory must be unique per run: {guest_directory}"
    );
    let report = collector.run(&mockable::DefaultEnv);
    assert_eq!(report.paths.len(), 2);

    let invocations = fx.runner.invocations();
    let first_ssh = invocations
        .iter()
        .find(|invocation| {
            invocation
                .args
                .last()
                .and_then(|arg| arg.to_str())
                .is_some_and(|last| last.contains("-path './results dir'"))
        })
        .expect("first digest command");
    assert_eq!(first_ssh.program, "ssh");
    let command = first_ssh
        .args
        .last()
        .and_then(|arg| arg.to_str())
        .expect("the remote command is the last argument");
    let expected_redirect = format!("> {guest_directory}/0.sha256");
    assert!(
        command.contains("find . -mindepth 1")
            && command.contains("-path './results dir'")
            && command.contains("-type f -execdir sh -c")
            && command.contains("iflag=nofollow,nonblock"),
        "the digest command must walk from the root and quote the path: {command}"
    );
    assert!(
        command.contains(&expected_redirect),
        "the digest listing must land in the run directory: {command}"
    );
    let second_digest = format!("> {guest_directory}/1.sha256");
    let second_ssh = invocations
        .iter()
        .find(|invocation| {
            invocation
                .args
                .last()
                .and_then(|arg| arg.to_str())
                .is_some_and(|last| last.contains(&second_digest))
        })
        .expect("second path has its own listing index");
    assert_eq!(second_ssh.program, "ssh");
}

#[rstest]
#[case(Some(23), "23")]
#[case(None, "unknown")]
fn a_failed_transfer_is_retried_then_reported(#[case] code: Option<i32>, #[case] expected: &str) {
    let fx = fixture(&["results"]);
    fx.runner.push_success();
    fx.runner.push_success();
    for _ in 0..3 {
        fx.runner.push_exit_code(1);
        fx.runner.push_output(code, "", "rsync: connection reset");
    }
    fx.runner.push_success();

    let report = Collector::new(&fx.syncer, &fx.networking, &fx.request)
        .with_policy(fast_policy(3))
        .run(&mockable::DefaultEnv);

    let path = report.paths.first().expect("one path report");
    assert_eq!(path.status, CollectStatus::Failed);
    assert_eq!(path.attempts, 3);
    assert!(path.verification.is_none());
    assert!(
        path.last_error
            .as_deref()
            .is_some_and(|error| error.contains("exited with status") && error.contains(expected)),
        "the last error must report the status: {:?}",
        path.last_error
    );
    assert_eq!(
        fx.runner.invocations().len(),
        9,
        "setup, boundary check, three digest commands, three transfers and cleanup"
    );
}

#[test]
fn a_transfer_retry_recovers_after_a_non_zero_status() {
    let fx = fixture(&["results"]);
    fx.runner.push_success();
    fx.runner.push_success();
    // Digest attempts each run a command and a fetch; the scripted fetch
    // cannot read a listing file, so both digest attempts are consumed before
    // the transfer starts.
    for _ in 0..2 {
        fx.runner.push_success();
        fx.runner.push_success();
    }
    // Transfer fails once, then succeeds on the second attempt.
    fx.runner.push_failure(12);
    fx.runner.push_success();
    fx.runner.push_success();

    let report = Collector::new(&fx.syncer, &fx.networking, &fx.request)
        .with_policy(CollectionPolicy {
            max_attempts: 2,
            retry_delay: Duration::ZERO,
            digest_timeout: super::DEFAULT_COLLECTION_DIGEST_TIMEOUT,
        })
        .run(&mockable::DefaultEnv);

    let path = report.paths.first().expect("one path report");
    assert_eq!(
        path.attempts, 2,
        "the transfer must have been attempted twice: {path:?}"
    );
    assert_eq!(
        path.status,
        CollectStatus::Unverified,
        "the transfer recovered, so only verification is unavailable: {path:?}"
    );
    assert_eq!(
        path.verification
            .as_ref()
            .map(|verification| verification.status),
        Some(VerificationStatus::Unavailable)
    );
}

#[test]
fn a_failure_for_one_path_does_not_stop_later_paths() {
    let fx = fixture(&["first", "second"]);
    fx.runner.push_success();
    // first: boundary check passes, digest command fails, transfer fails.
    fx.runner.push_success();
    fx.runner.push_exit_code(1);
    fx.runner.push_failure(23);
    // second: boundary check passes, digest command fails, transfer succeeds.
    fx.runner.push_success();
    fx.runner.push_exit_code(1);
    fx.runner.push_success();
    fx.runner.push_success();

    let report = Collector::new(&fx.syncer, &fx.networking, &fx.request)
        .with_policy(fast_policy(1))
        .run(&mockable::DefaultEnv);

    assert_eq!(report.paths.len(), 2);
    let first = report.paths.first().expect("first report");
    let second = report.paths.get(1).expect("second report");
    assert_eq!(first.path, "first");
    assert_eq!(first.status, CollectStatus::Failed);
    assert_eq!(second.path, "second");
    assert_eq!(second.status, CollectStatus::Unverified);
}
