//! Unit tests for the collection driver's retry and failure isolation policy.
//!
//! These tests use the scripted runner, so they exercise the driver's command
//! sequence, retry counts and report classification without spawning rsync or
//! ssh. The filesystem-backed double in `tests/collect/` covers the transfer
//! and verification of real bytes.

use std::time::Duration;

use camino::Utf8PathBuf;
use rstest::rstest;
use tempfile::TempDir;

use super::{
    CollectPath,
    CollectStatus,
    CollectionPolicy,
    CollectionRequest,
    Collector,
    VerificationStatus,
};
use crate::{
    backend::InstanceNetworking,
    sync::{SyncConfig, Syncer},
    test_support::ScriptedRunner,
};

/// A syncer and prepared request for one or more paths under a temporary
/// directory.
struct Fixture {
    request: CollectionRequest,
    syncer: Syncer<ScriptedRunner>,
    runner: ScriptedRunner,
    networking: InstanceNetworking,
    _temp: TempDir,
}

/// Builds the fixture, creating the destination inside a temporary directory.
fn fixture(paths: &[&str]) -> Fixture {
    let temp = TempDir::new().expect("temp dir");
    let destination = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .expect("UTF-8 path")
        .join("artefacts");
    let parsed = paths
        .iter()
        .map(|raw| CollectPath::parse(raw).expect("valid path"))
        .collect::<Vec<_>>();
    let request = CollectionRequest::new(parsed, &destination).expect("destination prepares");
    let runner = ScriptedRunner::new();
    let config = SyncConfig {
        rsync_bin: String::from("rsync"),
        ssh_bin: String::from("ssh"),
        ssh_user: String::from("ubuntu"),
        remote_path: String::from("/remote"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: false,
        create_cache_directories: false,
    };
    let syncer = Syncer::new(config, runner.clone()).expect("config validates");
    Fixture {
        request,
        syncer,
        runner,
        networking: InstanceNetworking {
            public_ip: "127.0.0.1".parse().expect("loopback"),
            ssh_port: 22,
        },
        _temp: temp,
    }
}

/// A policy with no delay, so retry tests complete immediately.
fn fast_policy(attempts: u32) -> CollectionPolicy {
    CollectionPolicy {
        max_attempts: attempts,
        retry_delay: Duration::ZERO,
    }
}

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
    // Digest command exits 1; transfer succeeds.
    fx.runner.push_exit_code(1);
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
    // First digest command fails, second succeeds and is followed by the
    // digest fetch and the transfer.
    fx.runner.push_exit_code(1);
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
        4,
        "two digest commands, one digest fetch and one transfer: {:?}",
        fx.runner.invocations()
    );
}

#[test]
fn the_digest_command_is_quoted_and_writes_a_per_index_listing() {
    let fx = fixture(&["results dir", "other"]);
    fx.runner.push_exit_code(1);
    fx.runner.push_failure(23);
    fx.runner.push_exit_code(1);
    fx.runner.push_success();

    let report = Collector::new(&fx.syncer, &fx.networking, &fx.request)
        .with_policy(fast_policy(1))
        .run(&mockable::DefaultEnv);
    assert_eq!(report.paths.len(), 2);

    let invocations = fx.runner.invocations();
    let first_ssh = invocations.first().expect("first digest command");
    assert_eq!(first_ssh.program, "ssh");
    let command = first_ssh
        .args
        .last()
        .and_then(|arg| arg.to_str())
        .expect("the remote command is the last argument");
    assert!(
        command.contains("find './results dir' -type f -exec sha256sum --zero -- {} + > /tmp/mriya-collect-0.sha256"),
        "the digest command must quote the path and name the index: {command}"
    );
    let second_ssh = invocations
        .iter()
        .find(|invocation| {
            invocation
                .args
                .last()
                .and_then(|arg| arg.to_str())
                .is_some_and(|last| last.contains("/tmp/mriya-collect-1.sha256"))
        })
        .expect("second path has its own listing index");
    assert_eq!(second_ssh.program, "ssh");
}

#[rstest]
#[case(Some(23), "23")]
#[case(None, "unknown")]
fn a_failed_transfer_is_retried_then_reported(#[case] code: Option<i32>, #[case] expected: &str) {
    let fx = fixture(&["results"]);
    for _ in 0..3 {
        fx.runner.push_exit_code(1);
        fx.runner.push_output(code, "", "rsync: connection reset");
    }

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
        6,
        "three digest commands and three transfers"
    );
}

#[test]
fn a_transfer_retry_recovers_after_a_non_zero_status() {
    let fx = fixture(&["results"]);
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

    let report = Collector::new(&fx.syncer, &fx.networking, &fx.request)
        .with_policy(CollectionPolicy {
            max_attempts: 2,
            retry_delay: Duration::ZERO,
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
    // first: digest command fails, transfer fails.
    fx.runner.push_exit_code(1);
    fx.runner.push_failure(23);
    // second: digest command fails, transfer succeeds.
    fx.runner.push_exit_code(1);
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

/// Stages a pre-written digest listing so the scripted fetch reads it back.
fn stage_listing(request: &CollectionRequest, listing: &[u8]) -> Result<(), std::io::Error> {
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(
        request.destination(),
        cap_std::ambient_authority(),
    )?;
    dir.create_dir_all(".mriya-collect/tmp")?;
    dir.write(".mriya-collect/tmp/mriya-collect-0.sha256", listing)
}

#[rstest]
#[case::fetch_read_failure(None)]
#[case::successful_listing_read(Some(&b""[..]))]
fn the_staging_directory_is_removed_after_the_digest_step(
    #[case] staged_listing: Option<&[u8]>,
) -> Result<(), std::io::Error> {
    let fx = fixture(&["results"]);
    if let Some(listing) = staged_listing {
        stage_listing(&fx.request, listing)?;
    }
    assert_staging_cleaned(&fx, staged_listing.is_some());
    Ok(())
}

/// Runs the collector with a staged listing and asserts cleanup and status.
fn assert_staging_cleaned(fx: &Fixture, has_listing: bool) {
    // Digest command, digest fetch, then the transfer.
    fx.runner.push_success();
    fx.runner.push_success();
    fx.runner.push_success();

    let report = Collector::new(&fx.syncer, &fx.networking, &fx.request)
        .with_policy(fast_policy(1))
        .run(&mockable::DefaultEnv);
    assert_eq!(report.paths.len(), 1);

    let path = report.paths.first().expect("one path report");
    let expected = if has_listing {
        CollectStatus::Collected
    } else {
        CollectStatus::Unverified
    };
    assert_eq!(path.status, expected, "staged={has_listing}: {path:?}");
    assert!(
        !fx.request.staging_directory().exists(),
        "the staging directory must not remain in the destination"
    );
}
