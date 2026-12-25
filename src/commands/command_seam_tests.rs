//! Unit tests for the command workflows' injected seams.
//!
//! Each test supplies a configuration loader, clock, run-identifier source,
//! environment and monotonic clock directly. A strict environment panics on
//! any read, so a test that reaches setup or dispatch with an unexpected
//! lookup fails rather than silently falling back to the process environment.

use std::time::Duration;

use camino::Utf8PathBuf;
use rstest::rstest;

use super::{
    compare::{compare_command_with, prepare_compare},
    run::{prepare_run, run_command_with},
};
use crate::CliError;

#[path = "command_seam_support.rs"]
mod support;

use support::{
    FixedLoader,
    compare_command,
    fixed_now,
    read_manifest,
    request_env,
    run_command,
    scaleway_config,
    seams_with_env,
    strict_env,
    sync_config,
};

/// Asserts a setup failure manifest carries the fixed clock and run id, the
/// failed outcome and the expected message, and optionally the request.
fn assert_setup_failure_manifest(manifest_path: &camino::Utf8Path, expected: &SetupScenario) {
    let manifest = read_manifest(manifest_path);
    let timestamps = (
        manifest.created_at.as_str(),
        manifest.finished_at.as_deref(),
    );
    let outcome = manifest.outcome;
    assert_eq!(
        manifest.run_id, "run-fixed",
        "the run id must come from the injected source"
    );
    assert_eq!(
        timestamps,
        ("2026-03-04T05:06:07Z", Some("2026-03-04T05:06:07Z")),
        "timestamps must come from the injected clock"
    );
    assert_eq!(
        manifest.request.is_some(),
        expected.has_request,
        "request recording depends on how far setup reached"
    );
    assert_eq!(outcome.status, mriya::RunStatus::Failed);
    assert_eq!(outcome.message.as_deref(), Some(expected.message));
}

/// Runs either command workflow against seams whose loader answers with one
/// failure, returning the manifest path and the error it produced.
async fn run_and_expect_setup_failure(
    scenario: &SetupScenario,
) -> (tempfile::TempDir, String, CliError) {
    let directory = tempfile::TempDir::new().expect("a temporary directory");
    let manifest_path = directory.path().join("manifest.json");
    let manifest_text = manifest_path.to_str().expect("a UTF-8 path").to_owned();
    let loader = FixedLoader {
        scaleway: if scenario.scaleway_fails {
            Err(scenario.failure)
        } else {
            Ok(scaleway_config())
        },
        sync: if scenario.scaleway_fails {
            Ok(sync_config())
        } else {
            Err(scenario.failure)
        },
        directory: Ok(Utf8PathBuf::from(".")),
    };
    let env = if scenario.scaleway_fails {
        strict_env()
    } else {
        request_env()
    };
    let seams = seams_with_env(&loader, env);
    let err = match scenario.command {
        SetupCommand::Run => {
            let command = run_command(Some(&manifest_text), vec!["echo", "ok"]);
            run_command_with(command, &seams)
                .await
                .expect_err("a setup failure must surface")
        }
        SetupCommand::Compare => {
            let command = compare_command(&manifest_text, vec!["echo", "ok"]);
            compare_command_with(command, &seams)
                .await
                .expect_err("a setup failure must surface")
        }
    };
    (directory, manifest_text, err)
}

/// Which command workflow a scenario exercises.
#[derive(Clone, Copy, Debug)]
enum SetupCommand {
    Run,
    Compare,
}

/// One setup-failure scenario and the manifest it must leave behind.
#[derive(Clone, Copy, Debug)]
struct SetupScenario {
    /// Which command workflow runs.
    command: SetupCommand,
    /// Loader message for the failing configuration source.
    failure: &'static str,
    /// Whether the Scaleway configuration (rather than sync) fails.
    scaleway_fails: bool,
    /// Expected manifest outcome message.
    message: &'static str,
    /// Whether the built request must be recorded before the failure.
    has_request: bool,
}

#[rstest]
#[case::run_config(SetupScenario {
    command: SetupCommand::Run,
    failure: "no configuration",
    scaleway_fails: true,
    message: "configuration error",
    has_request: false,
})]
#[case::compare_config(SetupScenario {
    command: SetupCommand::Compare,
    failure: "no configuration",
    scaleway_fails: true,
    message: "configuration error",
    has_request: false,
})]
#[case::run_sync(SetupScenario {
    command: SetupCommand::Run,
    failure: "no sync configuration",
    scaleway_fails: false,
    message: "configuration error",
    has_request: true,
})]
#[case::compare_sync(SetupScenario {
    command: SetupCommand::Compare,
    failure: "no sync configuration",
    scaleway_fails: false,
    message: "configuration error",
    has_request: true,
})]
#[tokio::test]
async fn setup_failures_record_a_manifest_with_injected_clock_and_run_id(
    #[case] scenario: SetupScenario,
) {
    let (_directory, manifest_path, err) = run_and_expect_setup_failure(&scenario).await;

    assert!(matches!(err, CliError::Config(_)), "{err:?}");
    assert_setup_failure_manifest(camino::Utf8Path::new(&manifest_path), &scenario);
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

/// A loader that answers both configurations and the working directory.
fn valid_loader() -> FixedLoader {
    FixedLoader {
        scaleway: Ok(scaleway_config()),
        sync: Ok(sync_config()),
        directory: Ok(Utf8PathBuf::from(".")),
    }
}

/// The deadline two hours after the fixed monotonic instant.
///
/// The request lifetime is the configured 120 minutes, applied from the fixed
/// Unix second, so the resolved monotonic deadline lands exactly two hours
/// after the injected instant. A workflow that read the real monotonic clock
/// would differ by the fixed offset in [`fixed_now`].
fn expected_deadline() -> std::time::Instant { fixed_now() + Duration::from_hours(2) }

/// Which command workflow a deadline test prepares.
#[derive(Clone, Copy, Debug)]
enum DeadlineCommand {
    Run,
    Compare,
}

/// Writes a fresh manifest path and returns it alongside the temporary
/// directory that owns it.
fn manifest_destination() -> (tempfile::TempDir, String) {
    let directory = tempfile::TempDir::new().expect("a temporary directory");
    let path = directory.path().join("manifest.json");
    let text = path.to_str().expect("a UTF-8 path").to_owned();
    (directory, text)
}

/// Prepares `command` with the injected seams and returns its resolved
/// command deadline and gate deadline.
fn prepare_deadlines(
    command: DeadlineCommand,
) -> (Option<std::time::Instant>, Option<std::time::Instant>) {
    let loader = valid_loader();
    let seams = seams_with_env(&loader, request_env());
    let (_directory, manifest_text) = manifest_destination();
    match command {
        DeadlineCommand::Run => {
            let prepared = prepare_run(
                run_command(Some(&manifest_text), vec!["echo", "ok"]),
                &seams,
            )
            .expect("a valid configuration should prepare the run");
            (prepared.command_deadline(), prepared.gate_deadline())
        }
        DeadlineCommand::Compare => {
            let prepared =
                prepare_compare(compare_command(&manifest_text, vec!["echo", "ok"]), &seams)
                    .expect("a valid configuration should prepare the comparison");
            let (request_deadline, command_deadline) = prepared.deadlines();
            (command_deadline, request_deadline)
        }
    }
}

#[rstest]
#[case::run(DeadlineCommand::Run)]
#[case::compare(DeadlineCommand::Compare)]
fn deadlines_come_from_the_injected_monotonic_clock(#[case] command: DeadlineCommand) {
    let (command_deadline, gate_deadline) = prepare_deadlines(command);

    assert_eq!(
        command_deadline,
        Some(expected_deadline()),
        "the syncer and runner deadline must start from the injected instant"
    );
    assert_eq!(
        gate_deadline,
        Some(expected_deadline()),
        "the request and gate deadline must start from the injected instant"
    );
}
