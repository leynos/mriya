//! Reconciliation of a run's result with its manifest write.
//!
//! These command-layer tests exercise how `mriya run` combines a completed or
//! failed run with its provenance manifest. They verify that the reported
//! status, manifest outcome and exit code agree across success, command
//! failure, early failure and interrupted runs.

use std::net::{IpAddr, Ipv4Addr};

use mriya::{
    InstanceRequest,
    RunError,
    RunManifest,
    ScalewayBackend,
    ScalewayConfig,
    backend::InstanceNetworking,
    provenance::{
        GitIdentity,
        ManifestMode,
        ProvenanceError,
        RequestRecord,
        RunStatus,
        SourceIdentity,
        SourceInput,
    },
    sync::{DeadlineCommandRunner, RemoteCommandOutput, SyncConfig, Syncer},
    test_support::ScriptedRunner,
};
use rstest::rstest;

use super::{
    ManifestInputs,
    finish_recorded_run,
    manifest_for,
    staging_failure,
    with_staged_source,
};
use crate::{CliError, commands::record_cli_failure};

/// A submitted-request section with the required fields.
fn request() -> RequestRecord {
    RequestRecord {
        image_label: String::from("ubuntu"),
        instance_type: String::from("DEV1-S"),
        zone: String::from("fr-par-1"),
        architecture: String::from("x86_64"),
        cache_volume_id: None,
        boot_volume_type: None,
        boot_volume_size_gb: None,
        cloud_init_requested: false,
        run_id: Some(String::from("run-1")),
        expires_at_unix_seconds: None,
    }
}

fn output() -> RemoteCommandOutput {
    RemoteCommandOutput {
        exit_code: Some(0),
        stdout: String::new(),
        stderr: String::new(),
        wrapper: mriya::sync::WrapperOutcome::WorkloadFinished,
    }
}

#[test]
fn a_successful_run_with_a_written_manifest_returns_its_output() {
    let output = finish_recorded_run(Ok(output()), Ok(()));

    assert_eq!(output.expect("the output").exit_code, Some(0));
}

#[test]
fn a_failed_run_is_reported_even_when_the_manifest_was_written() {
    let err = finish_recorded_run(
        Err(RunError::InvalidCompare {
            message: String::from("one arm"),
        }),
        Ok(()),
    )
    .expect_err("the run failure must surface");

    assert!(matches!(err, CliError::Run { .. }), "{err:?}");
}

#[test]
fn a_manifest_failure_is_reported_when_the_run_succeeded() {
    let err = finish_recorded_run(
        Ok(output()),
        Err(CliError::Manifest(String::from("disk full"))),
    )
    .expect_err("the manifest failure must surface");

    assert!(err.to_string().contains("disk full"), "{err}");
}

#[test]
fn both_failures_are_reported_together() {
    let err = finish_recorded_run(
        Err(RunError::InvalidCompare {
            message: String::from("one arm"),
        }),
        Err(CliError::Manifest(String::from("disk full"))),
    )
    .expect_err("both failures must surface");

    assert!(err.to_string().contains("one arm"), "{err}");
    assert!(err.to_string().contains("disk full"), "{err}");
}

/// Which staging error the manifest status test supplies.
enum StagingFailure {
    /// A missing source records a failure.
    MissingSource,
    /// A deadline stop records an expiry.
    Expired,
}

impl StagingFailure {
    /// Builds this case's staging error.
    fn error(&self) -> ProvenanceError {
        match self {
            Self::MissingSource => ProvenanceError::MissingSource {
                path: camino::Utf8PathBuf::from("/missing"),
            },
            Self::Expired => ProvenanceError::StagingExpired {
                program: String::from("rsync"),
                stop_note: String::new(),
            },
        }
    }

    /// Returns the status the manifest must record.
    const fn expected_status(&self) -> RunStatus {
        match self {
            Self::MissingSource => RunStatus::Failed,
            Self::Expired => RunStatus::Expired,
        }
    }
}

/// A run identifier source returning one fixed value.
struct FixedRunIds(&'static str);

impl mriya::provenance::RunIdSource for FixedRunIds {
    fn next_run_id(&self) -> String { String::from(self.0) }
}

/// A clock reporting a fixed RFC 3339 timestamp.
struct FixedClock;

impl mriya::provenance::Clock for FixedClock {
    fn now_rfc3339(&self) -> String { String::from(FIXED_TIMESTAMP) }

    fn now_unix_seconds(&self) -> Result<u64, mriya::provenance::ClockError> { Ok(1_700_000_000) }
}

#[rstest]
#[case::missing_source(StagingFailure::MissingSource)]
#[case::expired(StagingFailure::Expired)]
fn a_staging_failure_writes_the_manifest_status(#[case] failure: StagingFailure) {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let raw_path = dir.path().join("manifest.json");
    let path = camino::Utf8PathBuf::from_path_buf(raw_path).expect("a UTF-8 path");
    let mut manifest = RunManifest::new_at(
        "run-1",
        ManifestMode::Run,
        request(),
        String::from("2026-01-01T00:00:00Z"),
    );
    let err = failure.error();

    let cli_err = staging_failure(path.as_str(), &mut manifest, &err, &FixedClock);

    assert!(matches!(cli_err, CliError::Provenance(_)), "{cli_err:?}");
    assert_eq!(
        manifest.outcome.status,
        failure.expected_status(),
        "the staging error must classify the recorded status"
    );
    assert!(path.exists(), "the failure record must be written");
    assert_eq!(
        manifest.finished_at.as_deref(),
        Some(FIXED_TIMESTAMP),
        "the failure timestamp must come from the injected clock"
    );
}

/// The fixed timestamp [`FixedClock`] reports.
const FIXED_TIMESTAMP: &str = "2026-02-03T04:05:06Z";

#[test]
fn a_run_manifest_uses_the_injected_clock_for_creation_and_finish() {
    let scaleway = ScalewayConfig {
        access_key: None,
        secret_key: String::from("dummy-secret"),
        default_organization_id: None,
        default_project_id: String::from("11111111-2222-3333-4444-555555555555"),
        default_zone: String::from("fr-par-1"),
        default_instance_type: String::from("DEV1-S"),
        default_image: String::from("Ubuntu 24.04 Noble Numbat"),
        default_architecture: String::from("x86_64"),
        default_volume_id: None,
        boot_volume_type: None,
        boot_volume_size_gb: None,
        cloud_init_user_data: None,
        cloud_init_user_data_file: None,
        max_lifetime_minutes: 120,
    };
    let backend = ScalewayBackend::new(scaleway).expect("the backend should build");
    let sync_config = SyncConfig {
        rsync_bin: String::from("rsync"),
        ssh_bin: String::from("ssh"),
        ssh_user: String::from("ubuntu"),
        remote_path: String::from("/remote/path"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: false,
        create_cache_directories: false,
    };
    let runner = DeadlineCommandRunner::new(
        std::time::Instant::now() + std::time::Duration::from_secs(3_600),
    );
    let syncer = Syncer::new(sync_config, runner).expect("the syncer should build");
    let request = InstanceRequest::builder()
        .image_label("ubuntu")
        .instance_type("DEV1-S")
        .zone("fr-par-1")
        .project_id("project")
        .architecture("x86_64")
        .build()
        .expect("the request should build");

    let mut manifest = manifest_for(
        &request,
        &backend,
        &syncer,
        &ManifestInputs {
            command: vec![String::from("echo"), String::from("ok")],
            clock: &FixedClock,
            run_ids: &FixedRunIds("run-fixed"),
        },
    );
    record_cli_failure(
        &mut manifest,
        &CliError::Config(String::from("config")),
        &FixedClock,
    );

    assert_eq!(manifest.created_at, FIXED_TIMESTAMP);
    assert_eq!(manifest.finished_at.as_deref(), Some(FIXED_TIMESTAMP));
}

#[test]
fn with_staged_source_exports_the_source_identity() {
    let sync_config = SyncConfig {
        rsync_bin: String::from("rsync"),
        ssh_bin: String::from("ssh"),
        ssh_user: String::from("ubuntu"),
        remote_path: String::from("/remote/path"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: false,
        create_cache_directories: false,
    };
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(sync_config, runner.clone()).expect("the syncer should build");
    let identity = SourceIdentity {
        arm: None,
        input: SourceInput::WorkingTree {
            path: String::from("/workspace"),
        },
        commit: Some(String::from("abc123")),
        tree_digest: String::from("sha256:deadbeef"),
        file_count: 3,
        total_bytes: 12,
        pinned_inputs: Vec::new(),
        git: Some(GitIdentity {
            commit: String::from("abc123"),
            dirty: true,
            dirty_paths: Vec::new(),
            dirty_count: 0,
            repository_root: String::from("."),
        }),
        git_unavailable_reason: None,
    };
    let staged_syncer = with_staged_source(syncer, &identity);
    let networking = InstanceNetworking {
        public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        ssh_port: 22,
    };

    staged_syncer
        .run_remote(&networking, "echo ok")
        .expect("the remote command should succeed");

    let invocation = runner.invocations().into_iter().next().expect("one call");
    let command = invocation.command_string();
    for expected in [
        "export MRIYA_SOURCE_COMMIT=abc123;",
        "export MRIYA_SOURCE_DIRTY=true;",
        "export MRIYA_SOURCE_DIGEST='sha256:deadbeef';",
    ] {
        assert!(command.contains(expected), "missing {expected}: {command}");
    }
}
