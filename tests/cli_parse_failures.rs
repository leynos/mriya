//! Binary tests for manifests written when clap rejects a command line.
//!
//! A parse failure exits with clap's usage status before either manifest
//! workflow runs. When the raw arguments name a manifest destination, the CLI
//! must still leave a partial failure record and keep clap's diagnostic.

use camino::{Utf8Path, Utf8PathBuf};
use mriya::{ManifestMode, RunManifest, RunStatus};
use tempfile::TempDir;

#[path = "common/isolated_binary.rs"]
mod isolated_binary;

#[path = "common/test_binary.rs"]
mod test_binary;

#[path = "common/test_constants.rs"]
mod test_constants;

/// Runs one `mriya` subcommand with `args` in the isolated environment.
fn run_cli(subcommand: &str, args: &[&str]) -> isolated_binary::CliOutput {
    let (mut command, _isolation) = isolated_binary::base_command(subcommand)
        .expect("the isolated mriya command should be created");
    command.args(args);
    isolated_binary::CliOutput::from_process_output(
        command
            .output()
            .expect("the isolated mriya command should run"),
    )
}

/// Builds a fresh manifest path and its parent directory.
fn manifest_path() -> (TempDir, Utf8PathBuf, String) {
    let directory = TempDir::new().expect("a temporary directory");
    let path = Utf8PathBuf::from_path_buf(directory.path().join("manifest.json"))
        .expect("a UTF-8 manifest path");
    let text = path.as_str().to_owned();
    (directory, path, text)
}

/// Reads a manifest written by the binary through a capability handle.
fn read_manifest(path: &Utf8Path) -> RunManifest {
    let parent = path.parent().expect("the manifest has a parent");
    let name = path.file_name().expect("the manifest has a file name");
    let text = cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .expect("the manifest directory should open")
        .read_to_string(name)
        .expect("the manifest should be written");
    serde_json::from_str(&text).expect("the manifest should parse as its schema")
}

/// Asserts the partial manifest records a parse failure for `mode`.
fn assert_parse_failure_manifest(path: &Utf8Path, mode: ManifestMode) {
    let manifest = read_manifest(path);
    assert_eq!(manifest.schema, 1);
    assert_eq!(manifest.mode, mode);
    assert_eq!(manifest.outcome.status, RunStatus::Failed);
    assert!(
        manifest
            .outcome
            .message
            .as_deref()
            .is_some_and(|message| message.starts_with("argument parsing failed")),
        "outcome: {:?}",
        manifest.outcome
    );
    assert!(manifest.request.is_none());
}

#[test]
fn run_records_a_missing_command_as_a_parse_failure_manifest() {
    let (_manifest_dir, manifest_path, manifest_text) = manifest_path();

    let captured = run_cli("run", &["--manifest", &manifest_text]);

    assert_eq!(captured.status_code, 2, "stderr: {}", captured.stderr);
    assert!(captured.stdout.is_empty(), "stdout: {}", captured.stdout);
    assert!(
        captured
            .stderr
            .contains("required arguments were not provided"),
        "stderr: {}",
        captured.stderr
    );
    assert_parse_failure_manifest(&manifest_path, ManifestMode::Run);
}

#[test]
fn compare_records_a_non_numeric_pairs_value_as_a_parse_failure_manifest() {
    let (_manifest_dir, manifest_path, manifest_text) = manifest_path();

    let captured = run_cli(
        "compare",
        &[
            "--ref",
            "baseline=HEAD~1",
            "--source",
            "candidate=.",
            "--pairs",
            "not-a-number",
            "--manifest",
            &manifest_text,
            "--",
            "cargo",
            "test",
        ],
    );

    assert_eq!(captured.status_code, 2, "stderr: {}", captured.stderr);
    assert!(
        captured.stderr.contains("invalid value 'not-a-number'"),
        "stderr: {}",
        captured.stderr
    );
    assert_parse_failure_manifest(&manifest_path, ManifestMode::Compare);
}

#[test]
fn run_reports_a_parse_failure_manifest_write_failure_beside_the_usage_error() {
    let directory = TempDir::new().expect("a temporary directory");
    let missing_parent = format!("{}/missing/manifest.json", directory.path().display());

    let captured = run_cli("run", &["--manifest", &missing_parent]);

    assert_eq!(captured.status_code, 2, "stderr: {}", captured.stderr);
    assert!(
        captured
            .stderr
            .contains("required arguments were not provided"),
        "stderr: {}",
        captured.stderr
    );
    assert!(
        captured
            .stderr
            .contains("manifest error: could not write manifest"),
        "stderr: {}",
        captured.stderr
    );
}

#[test]
fn compare_reports_a_parse_failure_manifest_write_failure_beside_the_usage_error() {
    let directory = TempDir::new().expect("a temporary directory");
    let missing_parent = format!("{}/missing/manifest.json", directory.path().display());

    let captured = run_cli(
        "compare",
        &[
            "--ref",
            "baseline=HEAD~1",
            "--source",
            "candidate=.",
            "--pairs",
            "not-a-number",
            "--manifest",
            &missing_parent,
            "--",
            "cargo",
            "test",
        ],
    );

    assert_eq!(captured.status_code, 2, "stderr: {}", captured.stderr);
    assert!(
        captured.stderr.contains("invalid value 'not-a-number'"),
        "stderr: {}",
        captured.stderr
    );
    assert!(
        captured
            .stderr
            .contains("manifest error: could not write manifest"),
        "stderr: {}",
        captured.stderr
    );
}

#[test]
fn a_documented_run_example_stops_before_provisioning_with_a_failure_manifest() {
    let (_manifest_dir, manifest_path, manifest_text) = manifest_path();

    let captured = run_cli(
        "run",
        &[
            "--manifest",
            &manifest_text,
            "--",
            "cargo",
            "test",
            "fail\tclosed",
        ],
    );

    assert_eq!(captured.status_code, 1, "stderr: {}", captured.stderr);
    assert!(
        captured.stderr.contains("control characters"),
        "stderr: {}",
        captured.stderr
    );
    let manifest = read_manifest(&manifest_path);
    assert_eq!(manifest.mode, ManifestMode::Run);
    assert_eq!(manifest.outcome.status, RunStatus::Failed);
}
