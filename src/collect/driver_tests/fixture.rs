//! Shared fixture for the collection driver tests.

use std::time::Duration;

use camino::Utf8PathBuf;
use tempfile::TempDir;

use super::super::{
    CollectPath,
    CollectStatus,
    CollectionPolicy,
    CollectionReport,
    CollectionRequest,
    Collector,
    PathReport,
};
use crate::{
    backend::InstanceNetworking,
    sync::{SyncConfig, Syncer},
    test_support::ScriptedRunner,
};

/// A syncer and prepared request for one or more paths under a temporary
/// directory.
pub(super) struct Fixture {
    pub(super) request: CollectionRequest,
    pub(super) syncer: Syncer<ScriptedRunner>,
    pub(super) runner: ScriptedRunner,
    pub(super) networking: InstanceNetworking,
    pub(super) _temp: TempDir,
}

/// Builds the fixture, creating the destination inside a temporary directory.
pub(super) fn fixture(paths: &[&str]) -> Fixture {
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
pub(super) fn fast_policy(attempts: u32) -> CollectionPolicy {
    CollectionPolicy {
        max_attempts: attempts,
        retry_delay: Duration::ZERO,
        digest_timeout: super::super::DEFAULT_COLLECTION_DIGEST_TIMEOUT,
    }
}

/// Returns the single path report from `report`.
pub(super) fn single_path(report: &CollectionReport) -> &PathReport {
    let Some(path) = report.paths.first() else {
        panic!("expected one path report in {report:?}");
    };
    path
}

/// The expected outcome of one collected path.
pub(super) struct ExpectedOutcome {
    /// Expected status word.
    pub(super) status: CollectStatus,
    /// Expected attempt count.
    pub(super) attempts: u32,
    /// Expected substring of the last error.
    pub(super) fragment: &'static str,
}

/// Asserts `path` reported `expected`, naming the scenario in `message`.
pub(super) fn assert_path_outcome(path: &PathReport, expected: &ExpectedOutcome, message: &str) {
    assert_eq!(path.status, expected.status, "{message}: {path:?}");
    assert_eq!(path.attempts, expected.attempts, "{message}: {path:?}");
    assert!(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains(expected.fragment)),
        "{message}: {:?}",
        path.last_error
    );
}

/// Asserts `fx` made exactly `expected` invocations, as the message names.
pub(super) fn assert_invocations(fx: &Fixture, expected: usize, context: &str) {
    let invocations = fx.runner.invocations();
    assert_eq!(invocations.len(), expected, "{context}: {invocations:?}");
}

/// Pushes `count` successful responses onto `fx`'s scripted runner.
pub(super) fn push_successes(fx: &Fixture, count: usize) {
    for _ in 0..count {
        fx.runner.push_success();
    }
}

/// Builds a collector for `fx` with `policy`.
pub(super) fn collector_for(
    fx: &Fixture,
    policy: super::super::CollectionPolicy,
) -> Collector<'_, ScriptedRunner> {
    Collector::new(&fx.syncer, &fx.networking, &fx.request).with_policy(policy)
}
