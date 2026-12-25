//! Unit tests for the command workflows' injected seams.
//!
//! Each test supplies a configuration loader, clock, run-identifier source,
//! environment and monotonic clock directly. A strict environment panics on
//! any read, so a test that reaches setup or dispatch with an unexpected
//! lookup fails rather than silently falling back to the process environment.

use camino::Utf8PathBuf;

use super::{CliSeams, compare::compare_command_with, run::run_command_with};
use crate::CliError;

#[path = "command_seam_support.rs"]
mod support;

use support::{
    FixedLoader,
    compare_command,
    read_manifest,
    request_env,
    run_command,
    scaleway_config,
    seams_with_env,
    strict_env,
    sync_config,
};

/// Builds seams with the fixed clock, run identifier and loader.
fn seams(loader: &FixedLoader) -> CliSeams<'_> { seams_with_env(loader, strict_env()) }

#[tokio::test]
async fn run_setup_failure_uses_injected_clock_and_run_id() {
    let directory = tempfile::TempDir::new().expect("a temporary directory");
    let manifest_path = directory.path().join("manifest.json");
    let manifest_text = manifest_path.to_str().expect("a UTF-8 path").to_owned();
    let loader = FixedLoader {
        scaleway: Err("no configuration"),
        sync: Ok(sync_config()),
        directory: Ok(Utf8PathBuf::from(".")),
    };

    let err = run_command_with(
        run_command(Some(&manifest_text), vec!["echo", "ok"]),
        &seams(&loader),
    )
    .await
    .expect_err("a configuration failure must surface");
    assert!(matches!(err, CliError::Config(_)), "{err:?}");
    let manifest = read_manifest(camino::Utf8Path::new(&manifest_text));
    assert_eq!(manifest.run_id, "run-fixed");
    assert_eq!(manifest.created_at, "2026-03-04T05:06:07Z");
    assert_eq!(
        manifest.finished_at.as_deref(),
        Some("2026-03-04T05:06:07Z")
    );
    assert_eq!(manifest.outcome.status, mriya::RunStatus::Failed);
    assert_eq!(
        manifest.outcome.message.as_deref(),
        Some("configuration error")
    );
    assert!(manifest.request.is_none());
}

#[tokio::test]
async fn run_sync_config_failure_records_the_built_request() {
    let directory = tempfile::TempDir::new().expect("a temporary directory");
    let manifest_path = directory.path().join("manifest.json");
    let manifest_text = manifest_path.to_str().expect("a UTF-8 path").to_owned();
    let loader = FixedLoader {
        scaleway: Ok(scaleway_config()),
        sync: Err("no sync configuration"),
        directory: Ok(Utf8PathBuf::from(".")),
    };
    let seams = seams_with_env(&loader, request_env());

    let err = run_command_with(
        run_command(Some(&manifest_text), vec!["echo", "ok"]),
        &seams,
    )
    .await
    .expect_err("a sync configuration failure must surface");
    assert!(matches!(err, CliError::Config(_)), "{err:?}");
    let manifest = read_manifest(camino::Utf8Path::new(&manifest_text));
    assert_eq!(manifest.run_id, "run-fixed");
    assert!(
        manifest.request.is_some(),
        "the request must be recorded before sync setup fails"
    );
    assert_eq!(manifest.outcome.status, mriya::RunStatus::Failed);
    assert_eq!(
        manifest.outcome.message.as_deref(),
        Some("configuration error")
    );
}

#[tokio::test]
async fn compare_setup_failure_uses_injected_clock_and_run_id() {
    let directory = tempfile::TempDir::new().expect("a temporary directory");
    let manifest_path = directory.path().join("manifest.json");
    let manifest_text = manifest_path.to_str().expect("a UTF-8 path").to_owned();
    let loader = FixedLoader {
        scaleway: Err("no configuration"),
        sync: Ok(sync_config()),
        directory: Ok(Utf8PathBuf::from(".")),
    };

    let err = compare_command_with(
        compare_command(&manifest_text, vec!["echo", "ok"]),
        &seams(&loader),
    )
    .await
    .expect_err("a configuration failure must surface");
    assert!(matches!(err, CliError::Config(_)), "{err:?}");
    let manifest = read_manifest(camino::Utf8Path::new(&manifest_text));
    assert_eq!(manifest.run_id, "run-fixed");
    assert_eq!(manifest.created_at, "2026-03-04T05:06:07Z");
    assert_eq!(
        manifest.finished_at.as_deref(),
        Some("2026-03-04T05:06:07Z")
    );
    assert_eq!(manifest.outcome.status, mriya::RunStatus::Failed);
    assert_eq!(
        manifest.outcome.message.as_deref(),
        Some("configuration error")
    );
    assert!(manifest.request.is_none());
}

#[tokio::test]
async fn compare_sync_config_failure_records_the_built_request() {
    let directory = tempfile::TempDir::new().expect("a temporary directory");
    let manifest_path = directory.path().join("manifest.json");
    let manifest_text = manifest_path.to_str().expect("a UTF-8 path").to_owned();
    let loader = FixedLoader {
        scaleway: Ok(scaleway_config()),
        sync: Err("no sync configuration"),
        directory: Ok(Utf8PathBuf::from(".")),
    };
    let seams = seams_with_env(&loader, request_env());

    let err = compare_command_with(compare_command(&manifest_text, vec!["echo", "ok"]), &seams)
        .await
        .expect_err("a sync configuration failure must surface");
    assert!(matches!(err, CliError::Config(_)), "{err:?}");
    let manifest = read_manifest(camino::Utf8Path::new(&manifest_text));
    assert_eq!(manifest.run_id, "run-fixed");
    assert!(
        manifest.request.is_some(),
        "the request must be recorded before sync setup fails"
    );
    assert_eq!(manifest.outcome.status, mriya::RunStatus::Failed);
    assert_eq!(
        manifest.outcome.message.as_deref(),
        Some("configuration error")
    );
}

#[tokio::test]
async fn compare_invalid_arms_record_a_failure_manifest() {
    let directory = tempfile::TempDir::new().expect("a temporary directory");
    let manifest_path = directory.path().join("manifest.json");
    let manifest_text = manifest_path.to_str().expect("a UTF-8 path").to_owned();
    let loader = FixedLoader {
        scaleway: Ok(scaleway_config()),
        sync: Ok(sync_config()),
        directory: Ok(Utf8PathBuf::from(".")),
    };
    let seams = seams_with_env(&loader, request_env());
    let mut command = compare_command(&manifest_text, vec!["echo", "ok"]);
    command.sources = vec![
        crate::cli::OrderedArm::at(1, "same=."),
        crate::cli::OrderedArm::at(2, "same=."),
    ];

    let err = compare_command_with(command, &seams)
        .await
        .expect_err("duplicate arm names must be rejected");
    assert!(matches!(err, CliError::InvalidOverride { .. }), "{err:?}");
    let manifest = read_manifest(camino::Utf8Path::new(&manifest_text));
    assert_eq!(manifest.outcome.status, mriya::RunStatus::Failed);
    assert!(
        manifest
            .outcome
            .message
            .as_deref()
            .is_some_and(|message| message.contains("arm names must be unique")),
        "outcome: {:?}",
        manifest.outcome
    );
}

#[test]
fn a_missing_working_directory_still_records_a_failure_manifest() {
    let directory = tempfile::TempDir::new().expect("a temporary directory");
    let manifest_path = directory.path().join("manifest.json");
    let manifest_text = manifest_path.to_str().expect("a UTF-8 path").to_owned();
    let loader = FixedLoader {
        scaleway: Ok(scaleway_config()),
        sync: Ok(sync_config()),
        directory: Err("no working directory"),
    };
    let seams = seams_with_env(&loader, request_env());
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");

    let err = runtime
        .block_on(run_command_with(
            run_command(Some(&manifest_text), vec!["echo", "ok"]),
            &seams,
        ))
        .expect_err("a missing working directory must surface");
    assert!(matches!(err, CliError::Config(_)), "{err:?}");
    let manifest = read_manifest(camino::Utf8Path::new(&manifest_text));
    assert_eq!(manifest.outcome.status, mriya::RunStatus::Failed);
    assert!(
        manifest
            .outcome
            .message
            .as_deref()
            .is_some_and(|message| message.contains("no working directory")),
        "outcome: {:?}",
        manifest.outcome
    );
}
