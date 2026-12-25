//! Binary-level tests for the `compare` and recorded `run` CLIs.

use camino::{Utf8Path, Utf8PathBuf};
use mriya::{ManifestMode, RunManifest, RunStatus};
use rstest::rstest;
use tempfile::TempDir;

#[path = "common/isolated_cli.rs"]
mod isolated_cli;

#[path = "common/isolated_compare.rs"]
mod isolated_compare;

#[path = "common/test_binary.rs"]
mod test_binary;

#[path = "common/test_constants.rs"]
mod test_constants;

/// Builds the environment every isolated `mriya` scenario uses.
fn environment() -> isolated_cli::RunEnvironment<'static> {
    isolated_cli::RunEnvironment {
        default_instance_type: test_constants::DEFAULT_INSTANCE_TYPE,
        default_image: isolated_cli::DEFAULT_IMAGE_LABEL,
        home: None,
        variables: &[],
    }
}

/// Runs an isolated `mriya compare` and returns its captured output.
fn run_compare(args: &[&str]) -> isolated_cli::CliOutput {
    let environment = environment();
    let output = isolated_compare::isolated_compare_command(&environment)
        .expect("the isolated compare command should be created")
        .execute(args)
        .expect("the isolated compare should complete");
    isolated_cli::CliOutput::from_process_output(output)
}

/// Opens the directory holding a temporary path through a capability handle.
fn directory_for(path: &Utf8Path) -> cap_std::fs_utf8::Dir {
    cap_std::fs_utf8::Dir::open_ambient_dir(path, cap_std::ambient_authority())
        .expect("the temporary directory should open")
}

/// Reads a manifest and checks that it parses as the current schema.
fn read_manifest(path: &Utf8PathBuf) -> RunManifest {
    let parent = path.parent().expect("the manifest has a parent");
    let name = path.file_name().expect("the manifest has a file name");
    let text = directory_for(parent)
        .read_to_string(name)
        .expect("the manifest should be written");
    serde_json::from_str(&text).expect("the manifest should parse as its schema")
}

/// Returns a UTF-8 temporary path.
fn path_text(path: &TempDir) -> String {
    path.path()
        .to_str()
        .expect("the temporary path should be UTF-8")
        .to_owned()
}

/// Builds a compare manifest path inside a fresh temporary directory.
fn manifest_path() -> (TempDir, Utf8PathBuf, String) {
    let directory = TempDir::new().expect("a temporary directory");
    let path = Utf8PathBuf::from_path_buf(directory.path().join("manifest.json"))
        .expect("a UTF-8 manifest path");
    let text = path.as_str().to_owned();
    (directory, path, text)
}

#[test]
fn compare_accepts_valid_arm_syntax_and_records_a_staging_failure() {
    let baseline = TempDir::new().expect("a baseline directory");
    let (_manifest_dir, manifest_path, manifest_text) = manifest_path();
    let baseline_arg = format!("baseline={}", path_text(&baseline));
    let candidate_arg = format!("candidate={}", baseline.path().join("missing").display());

    let captured = run_compare(&[
        "--source",
        &baseline_arg,
        "--source",
        &candidate_arg,
        "--manifest",
        &manifest_text,
        "--",
        "echo",
        "ok",
    ]);

    assert_eq!(captured.status_code, 1, "stderr: {}", captured.stderr);
    assert!(
        captured.stderr.contains("provenance error"),
        "stderr: {}",
        captured.stderr
    );
    let manifest = read_manifest(&manifest_path);
    assert_eq!(manifest.schema, 1);
    assert_eq!(manifest.mode, ManifestMode::Compare);
    assert_eq!(manifest.outcome.status, RunStatus::Failed);
    assert_eq!(
        manifest.sources.len(),
        1,
        "the first arm should be recorded before the second fails staging"
    );
    assert_eq!(
        manifest
            .sources
            .first()
            .and_then(|source| source.arm.as_deref()),
        Some("baseline")
    );
}

#[rstest]
#[case::fewer_pairs(&["--pairs", "2"], "at least five alternating pairs", false)]
#[case::duplicate_names(&[], "arm names must be unique", true)]
fn compare_rejects_invalid_arm_sets(
    #[case] extra: &[&str],
    #[case] diagnostic: &str,
    #[case] duplicate: bool,
) {
    let directory = TempDir::new().expect("a source directory");
    let (_manifest_dir, manifest_path, manifest_text) = manifest_path();
    let first = format!("arm={}", path_text(&directory));
    let second = if duplicate {
        first.clone()
    } else {
        format!("other={}", path_text(&directory))
    };
    let mut args = vec!["--source", first.as_str(), "--source", second.as_str()];
    args.extend_from_slice(extra);
    args.extend(["--manifest", manifest_text.as_str(), "--", "echo", "ok"]);

    let captured = run_compare(&args);

    assert_eq!(captured.status_code, 1, "stderr: {}", captured.stderr);
    assert!(
        captured.stderr.contains(diagnostic),
        "stderr: {}",
        captured.stderr
    );
    assert_eq!(
        read_manifest(&manifest_path).outcome.status,
        RunStatus::Failed
    );
}

#[test]
fn compare_rejects_an_option_like_ref() {
    let directory = TempDir::new().expect("a source directory");
    let (_manifest_dir, manifest_path, manifest_text) = manifest_path();
    let source = format!("candidate={}", path_text(&directory));

    let captured = run_compare(&[
        "--ref",
        "baseline=-HEAD",
        "--source",
        &source,
        "--manifest",
        &manifest_text,
        "--",
        "echo",
        "ok",
    ]);

    assert_eq!(captured.status_code, 1, "stderr: {}", captured.stderr);
    assert!(
        captured.stderr.contains("the ref must not begin with '-'"),
        "stderr: {}",
        captured.stderr
    );
    assert_eq!(
        read_manifest(&manifest_path).outcome.status,
        RunStatus::Failed
    );
}

#[test]
fn compare_requires_a_manifest_flag() {
    let directory = TempDir::new().expect("a source directory");
    let source = format!("arm={}", path_text(&directory));

    let captured = run_compare(&["--source", &source, "--", "echo", "ok"]);

    assert_eq!(captured.status_code, 2, "stderr: {}", captured.stderr);
    assert!(
        captured.stderr.contains("--manifest"),
        "stderr: {}",
        captured.stderr
    );
    assert!(
        captured.stderr.contains("required"),
        "stderr: {}",
        captured.stderr
    );
}

#[test]
fn compare_reports_a_manifest_write_failure_with_the_command_error() {
    let directory = TempDir::new().expect("a source directory");
    let source = format!("same={}", path_text(&directory));
    let missing_parent = format!("{}/missing/manifest.json", path_text(&directory));

    let captured = run_compare(&[
        "--source",
        &source,
        "--source",
        &source,
        "--manifest",
        &missing_parent,
        "--",
        "echo",
        "ok",
    ]);

    assert_eq!(captured.status_code, 1, "stderr: {}", captured.stderr);
    assert!(
        captured.stderr.contains("arm names must be unique"),
        "stderr: {}",
        captured.stderr
    );
    assert!(
        captured
            .stderr
            .contains("additionally, the manifest could not be written"),
        "stderr: {}",
        captured.stderr
    );
}

#[test]
fn compare_records_an_invalid_lifetime_as_a_failure_manifest() {
    let directory = TempDir::new().expect("a source directory");
    let (_manifest_dir, manifest_path, manifest_text) = manifest_path();
    let source = format!("arm={}", path_text(&directory));

    let captured = run_compare(&[
        "--source",
        &source,
        "--source",
        &source,
        "--manifest",
        &manifest_text,
        "--max-lifetime-minutes",
        "0",
        "--",
        "echo",
        "ok",
    ]);

    assert_eq!(captured.status_code, 1, "stderr: {}", captured.stderr);
    assert!(
        captured.stderr.contains("must be between 1 and 1440"),
        "stderr: {}",
        captured.stderr
    );
    let manifest = read_manifest(&manifest_path);
    assert_eq!(manifest.mode, ManifestMode::Compare);
    assert_eq!(manifest.outcome.status, RunStatus::Failed);
    assert!(
        manifest
            .outcome
            .message
            .as_deref()
            .is_some_and(|message| message.contains("must be between 1 and 1440")),
        "outcome: {:?}",
        manifest.outcome
    );
    assert!(manifest.request.is_none());
}

#[test]
fn run_records_a_missing_config_selector_as_a_failure_manifest() {
    let (_manifest_dir, manifest_path, manifest_text) = manifest_path();
    let environment = environment();
    let directory = TempDir::new().expect("a directory");
    let missing = directory.path().join("missing.toml");
    let run =
        isolated_cli::isolated_run_command_with_selector(&environment, Some(missing.as_os_str()))
            .expect("the isolated run command should be created");
    let captured = isolated_cli::CliOutput::from_process_output(
        run.execute(&["--manifest", &manifest_text])
            .expect("the isolated run should complete"),
    );

    assert_eq!(captured.status_code, 1, "stderr: {}", captured.stderr);
    assert!(
        captured
            .stderr
            .contains("required configuration file not found"),
        "stderr: {}",
        captured.stderr
    );
    let manifest = read_manifest(&manifest_path);
    assert_eq!(manifest.outcome.status, RunStatus::Failed);
    assert!(
        manifest
            .outcome
            .message
            .as_deref()
            .is_some_and(|message| message.contains("configuration error")),
        "outcome: {:?}",
        manifest.outcome
    );
    assert!(manifest.request.is_none());
}

#[test]
fn compare_records_a_missing_config_selector_as_a_failure_manifest() {
    let directory = TempDir::new().expect("a directory");
    let (_manifest_dir, manifest_path, manifest_text) = manifest_path();
    let missing = directory.path().join("missing.toml");
    let source = format!("arm={}", path_text(&directory));
    let environment = environment();
    let compare = isolated_compare::isolated_compare_command_with_selector(
        &environment,
        Some(missing.as_os_str()),
    )
    .expect("the isolated compare command should be created");
    let captured = isolated_cli::CliOutput::from_process_output(
        compare
            .execute(&[
                "--source",
                &source,
                "--source",
                &source,
                "--manifest",
                &manifest_text,
                "--",
                "echo",
                "ok",
            ])
            .expect("the isolated compare should complete"),
    );

    assert_eq!(captured.status_code, 1, "stderr: {}", captured.stderr);
    assert!(
        captured
            .stderr
            .contains("required configuration file not found"),
        "stderr: {}",
        captured.stderr
    );
    let manifest = read_manifest(&manifest_path);
    assert_eq!(manifest.mode, ManifestMode::Compare);
    assert_eq!(manifest.outcome.status, RunStatus::Failed);
    assert!(
        manifest
            .outcome
            .message
            .as_deref()
            .is_some_and(|message| message.contains("configuration error")),
        "outcome: {:?}",
        manifest.outcome
    );
    assert!(manifest.request.is_none());
}

#[test]
fn cli_commands_binary_ignores_retired_fake_controls() {
    let controls = [
        ("MRIYA_FAKE_RUN_ENABLE", "1"),
        ("MRIYA_FAKE_RUN_MODE", "exit-7"),
    ];
    let environment = isolated_cli::RunEnvironment {
        default_instance_type: test_constants::DEFAULT_INSTANCE_TYPE,
        default_image: isolated_cli::DEFAULT_IMAGE_LABEL,
        home: None,
        variables: &controls,
    };
    let run = isolated_cli::isolated_run_command(&environment)
        .expect("the isolated mriya command should be created");
    let output = run
        .execute(&[])
        .expect("the isolated mriya run should complete");
    let captured = isolated_cli::CliOutput::from_process_output(output);

    assert_eq!(captured.status_code, 1, "stderr: {}", captured.stderr);
    assert!(captured.stdout.is_empty(), "stdout: {}", captured.stdout);
    assert!(
        !captured.stderr.contains("fake-stdout"),
        "a retired fake control must not print fake output: {}",
        captured.stderr
    );
}
