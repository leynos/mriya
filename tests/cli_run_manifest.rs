//! Binary-level tests for the recorded `mriya run` manifest.

use camino::{Utf8Path, Utf8PathBuf};
use mriya::{ManifestMode, RunManifest, RunStatus};
use tempfile::TempDir;

#[path = "common/isolated_binary.rs"]
mod isolated_binary;

#[path = "common/isolated_cli.rs"]
mod isolated_cli;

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

/// Builds a manifest path inside a fresh temporary directory.
fn manifest_path() -> (TempDir, Utf8PathBuf, String) {
    let directory = TempDir::new().expect("a temporary directory");
    let path = Utf8PathBuf::from_path_buf(directory.path().join("manifest.json"))
        .expect("a UTF-8 manifest path");
    let text = path.as_str().to_owned();
    (directory, path, text)
}

#[test]
fn run_writes_a_schema_one_manifest_through_the_binary() {
    let (_manifest_dir, manifest_path, manifest_text) = manifest_path();
    let environment = environment();
    let run = isolated_cli::isolated_run_command(&environment)
        .expect("the isolated run command should be created");
    let captured = isolated_cli::CliOutput::from_process_output(
        run.execute(&["--manifest", &manifest_text])
            .expect("the isolated run should complete"),
    );

    assert_eq!(captured.status_code, 1, "stderr: {}", captured.stderr);
    let manifest = read_manifest(&manifest_path);
    assert_eq!(manifest.schema, 1);
    assert_eq!(manifest.mode, ManifestMode::Run);
    assert_eq!(manifest.outcome.status, RunStatus::Failed);
    assert!(
        manifest
            .outcome
            .message
            .as_deref()
            .is_some_and(|message| message.contains("control characters")),
        "outcome: {:?}",
        manifest.outcome
    );
}

#[test]
fn run_rejects_an_invalid_lifetime_but_still_writes_a_failure_manifest() {
    let (_manifest_dir, manifest_path, manifest_text) = manifest_path();
    let environment = environment();
    let run = isolated_cli::isolated_run_command(&environment)
        .expect("the isolated run command should be created");
    let captured = isolated_cli::CliOutput::from_process_output(
        run.execute(&["--manifest", &manifest_text, "--max-lifetime-minutes", "0"])
            .expect("the isolated run should complete"),
    );

    assert_eq!(captured.status_code, 1, "stderr: {}", captured.stderr);
    assert!(
        captured.stderr.contains("must be between 1 and 1440"),
        "stderr: {}",
        captured.stderr
    );
    assert!(captured.stdout.is_empty(), "stdout: {}", captured.stdout);
    let manifest = read_manifest(&manifest_path);
    assert_eq!(manifest.schema, 1);
    assert_eq!(manifest.mode, ManifestMode::Run);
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
    assert!(
        manifest.request.is_none(),
        "no request was built before the lifetime was rejected"
    );
}
