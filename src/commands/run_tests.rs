//! Reconciliation of a run's result with its manifest write.

use mriya::{
    RunError,
    RunManifest,
    provenance::{ManifestMode, ProvenanceError, RequestRecord, RunStatus},
    sync::RemoteCommandOutput,
};

use super::{finish_recorded_run, staging_failure};
use crate::CliError;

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

    assert!(matches!(err, CliError::Run(_)), "{err:?}");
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

#[test]
fn a_staging_failure_writes_a_failed_manifest() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let raw_path = dir.path().join("manifest.json");
    let path = camino::Utf8PathBuf::from_path_buf(raw_path).expect("a UTF-8 path");
    let mut manifest = RunManifest::new_at(
        "run-1",
        ManifestMode::Run,
        request(),
        String::from("2026-01-01T00:00:00Z"),
    );
    let err = ProvenanceError::MissingSource {
        path: camino::Utf8PathBuf::from("/missing"),
    };

    let cli_err = staging_failure(path.as_str(), &mut manifest, &err);

    assert!(matches!(cli_err, CliError::Provenance(_)), "{cli_err:?}");
    assert_eq!(manifest.outcome.status, RunStatus::Failed);
    assert!(path.exists(), "the failure record must be written");
}

#[test]
fn a_staging_expiry_writes_an_expired_manifest() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let raw_path = dir.path().join("manifest.json");
    let path = camino::Utf8PathBuf::from_path_buf(raw_path).expect("a UTF-8 path");
    let mut manifest = RunManifest::new_at(
        "run-1",
        ManifestMode::Run,
        request(),
        String::from("2026-01-01T00:00:00Z"),
    );
    let err = ProvenanceError::StagingExpired {
        program: String::from("rsync"),
        stop_note: String::new(),
    };

    let cli_err = staging_failure(path.as_str(), &mut manifest, &err);

    assert!(matches!(cli_err, CliError::Provenance(_)), "{cli_err:?}");
    assert_eq!(
        manifest.outcome.status,
        RunStatus::Expired,
        "a staging stop at the lifetime is an expiry"
    );
    assert!(path.exists(), "the failure record must be written");
}
