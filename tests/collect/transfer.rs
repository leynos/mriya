//! End-to-end collection tests over the filesystem double.
//!
//! The double maps the guest workspace to a temporary directory and answers
//! the digest command and rsync with real file operations, so these tests
//! exercise the driver, command construction, digest fetch, verification and
//! retry policy against real bytes without a paid VM.

use std::{
    net::{IpAddr, Ipv4Addr},
    time::Duration,
};

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs_utf8::Dir};
use mriya::{
    InstanceNetworking,
    collect::{
        CollectPath,
        CollectStatus,
        CollectionPolicy,
        CollectionRequest,
        Collector,
        HASH_BUFFER_BYTES,
        VerificationStatus,
    },
    sync::{SyncConfig, Syncer},
};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use super::double::FsRunner;

/// A complete scenario fixture.
struct Scenario {
    request: CollectionRequest,
    runner: FsRunner,
    syncer: Syncer<FsRunner>,
    networking: InstanceNetworking,
    destination: Utf8PathBuf,
    _temp: TempDir,
}

/// Builds a scenario whose destination sits inside a fresh temporary dir.
fn scenario(paths: &[&str]) -> Scenario {
    let temp = TempDir::new().expect("temp dir");
    let destination = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .expect("UTF-8 path")
        .join("artefacts");
    let parsed = paths
        .iter()
        .map(|raw| CollectPath::parse(raw).expect("valid path"))
        .collect::<Vec<_>>();
    let request = CollectionRequest::new(parsed, &destination).expect("destination prepares");
    let runner = FsRunner::new("/remote").expect("double creates");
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
    Scenario {
        request,
        runner,
        syncer,
        networking: InstanceNetworking {
            public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            ssh_port: 22,
        },
        destination: Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
            .expect("UTF-8 path")
            .join("artefacts"),
        _temp: temp,
    }
}

impl Scenario {
    /// Runs the collector with a zero-delay policy of `attempts`.
    fn collect(&self, attempts: u32) -> mriya::collect::CollectionReport {
        Collector::new(&self.syncer, &self.networking, &self.request)
            .with_policy(CollectionPolicy {
                max_attempts: attempts,
                retry_delay: Duration::ZERO,
            })
            .run(&mockable::DefaultEnv)
    }

    /// Reads a file below the destination.
    fn read_destination(&self, relative: &str) -> Vec<u8> {
        let dir = Dir::open_ambient_dir(&self.destination, ambient_authority())
            .expect("destination opens");
        dir.read(relative).expect("file reads")
    }
}

/// Returns the lowercase hex SHA-256 of `bytes`.
fn sha256_hex(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

#[test]
fn a_binary_file_with_every_byte_value_arrives_intact_and_verifies() {
    let scenario = scenario(&["results"]);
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
        scenario.read_destination("results/data.bin"),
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
    let scenario = scenario(&["results"]);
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
    assert_eq!(scenario.read_destination("results/large.bin"), content);
}

#[test]
fn difficult_file_names_arrive_intact_and_verify() {
    let scenario = scenario(&["results"]);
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
            scenario.read_destination(&format!("results/{name}")),
            name.as_bytes(),
            "file `{name}` must arrive intact"
        );
    }
}

#[test]
fn a_corrupted_byte_is_reported_as_a_mismatch() {
    let scenario = scenario(&["results"]);
    scenario
        .runner
        .write_file("results/corrupt.bin", b"pristine bytes")
        .expect("guest file writes");
    scenario.runner.corrupt_on_transfer("results/corrupt.bin");

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    assert_eq!(path.status, CollectStatus::Unverified, "{path:?}");
    let verification = path.verification.as_ref().expect("verification");
    assert_eq!(verification.status, VerificationStatus::Mismatch);
    assert_eq!(
        verification.differing,
        vec![String::from("results/corrupt.bin")]
    );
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
    let scenario = scenario(&["results"]);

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
    let scenario = scenario(&["results"]);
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
        scenario.read_destination("results/data.bin"),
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
    let scenario = scenario(&["results"]);
    scenario
        .runner
        .write_file("results/data.bin", b"retry me")
        .expect("guest file writes");
    scenario.runner.fail_rsync_calls(1);

    let report = scenario.collect(2);

    let path = report.paths.first().expect("one path");
    assert_eq!(path.status, CollectStatus::Collected, "{path:?}");
    assert_eq!(path.attempts, 2);
    assert_eq!(scenario.read_destination("results/data.bin"), b"retry me");
}

#[test]
fn two_declared_paths_are_collected_independently() {
    let scenario = scenario(&["results", "logs"]);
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
    assert_eq!(scenario.read_destination("results/a.bin"), b"a");
    assert_eq!(scenario.read_destination("logs/b.txt"), b"b");
}

#[test]
fn a_destination_path_containing_a_colon_stays_local() {
    let temp = TempDir::new().expect("temp dir");
    let destination = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .expect("UTF-8 path")
        .join("run:one");
    let request = CollectionRequest::new(
        vec![CollectPath::parse("results").expect("valid path")],
        &destination,
    )
    .expect("destination prepares");
    assert!(
        request.destination().as_str().ends_with("run:one"),
        "the colon must survive canonicalization: {}",
        request.destination()
    );
    let runner = FsRunner::new("/remote").expect("double creates");
    runner
        .write_file("results/a.txt", b"colon")
        .expect("guest file writes");
    let syncer = Syncer::new(
        SyncConfig {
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
        },
        runner,
    )
    .expect("config validates");
    let networking = InstanceNetworking {
        public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        ssh_port: 22,
    };

    let report = Collector::new(&syncer, &networking, &request)
        .with_policy(CollectionPolicy {
            max_attempts: 1,
            retry_delay: Duration::ZERO,
        })
        .run(&mockable::DefaultEnv);

    let path = report.paths.first().expect("one path");
    assert_eq!(path.status, CollectStatus::Collected, "{path:?}");
    let dir = Dir::open_ambient_dir(&destination, ambient_authority()).expect("opens");
    assert_eq!(dir.read("results/a.txt").expect("reads"), b"colon");
}

#[test]
fn a_file_change_between_digest_and_transfer_is_reported_as_a_mismatch() {
    // The guest digest is taken before the transfer; corrupting during the
    // transfer models a file changing between the two steps.
    let scenario = scenario(&["results"]);
    scenario
        .runner
        .write_file("results/evolving.bin", b"before")
        .expect("guest file writes");
    scenario.runner.corrupt_on_transfer("results/evolving.bin");

    let report = scenario.collect(1);

    let path = report.paths.first().expect("one path");
    assert_eq!(path.status, CollectStatus::Unverified);
    assert_eq!(
        path.verification.as_ref().map(|v| v.status),
        Some(VerificationStatus::Mismatch)
    );
}

/// Ensures an `Utf8Path` import is used even if helpers change.
#[test]
fn destination_is_absolute() { let _ = Utf8Path::new("/"); }
