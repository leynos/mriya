//! Binary-level tests for the `compare`, recorded `run` and janitor CLIs.

use std::io::Write as _;

use assert_cmd::cargo::cargo_bin_cmd;
use camino::{Utf8Path, Utf8PathBuf};
use cap_std::fs::PermissionsExt as _;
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

/// Writes a fake `scw` binary that records every invocation and returns dry-run
/// fixtures for an expired server and an expired orphan volume.
fn fake_scw(directory: &TempDir) -> (Utf8PathBuf, Utf8PathBuf) {
    let log = Utf8PathBuf::from_path_buf(directory.path().join("scw-calls.log"))
        .expect("a UTF-8 log path");
    let script_path =
        Utf8PathBuf::from_path_buf(directory.path().join("scw")).expect("a UTF-8 script path");
    let script = format!(
        concat!(
            "#!/bin/sh\n",
            "printf '%s\\n' \"$*\" >> '{}'\n",
            "case \"$1 $2 $3\" in\n",
            "  \"instance server list\") printf '%s\\n' '{{\"servers\":[{{\"id\":\"srv-expired\",",
            "\"zone\":\"fr-par-1\",\"tags\":[\"mriya\",\"ephemeral\",\"mriya-expires-1\"]}}],",
            "\"total_count\":1}}' ;;\n",
            "  \"instance server get\") printf '%s\\n' '{{\"id\":\"srv-expired\",",
            "\"Volumes\":[{{\"id\":\"vol-root\",\"boot\":true,\"volume_type\":\"l_ssd\"}}]}}' ;;\n",
            "  \"instance volume list\") printf '%s\\n' '{{\"volumes\":[{{\"id\":\"vol-orphan\",",
            "\"zone\":\"fr-par-1\",\"tags\":[\"mriya\",\"ephemeral\",\"mriya-expires-1\"]}}],",
            "\"total_count\":1}}' ;;\n",
            "  \"block volume list\") printf '%s\\n' '{{\"volumes\":[],\"total_count\":0}}' ;;\n",
            "  *) printf '%s\\n' '[]' ;;\n",
            "esac\n"
        ),
        log
    );
    let directory_path = Utf8Path::from_path(directory.path()).expect("a UTF-8 path");
    let script_dir = directory_for(directory_path);
    let mut script_file = script_dir
        .create("scw")
        .expect("the fake scw script should be created");
    script_file
        .write_all(script.as_bytes())
        .expect("the fake scw script should be written");
    script_dir
        .set_permissions("scw", cap_std::fs::Permissions::from_mode(0o755))
        .expect("the fake scw script should be executable");
    (script_path, log)
}

#[test]
fn janitor_expired_dry_run_issues_no_delete_command() {
    let directory = TempDir::new().expect("a temporary directory");
    let (script, log) = fake_scw(&directory);
    let mut command = cargo_bin_cmd!("mriya-janitor");
    command.env_clear().current_dir(directory.path()).args([
        "--project-id",
        "project",
        "--scw-bin",
        script.as_str(),
        "--expired",
        "--dry-run",
    ]);
    let output = command.output().expect("the janitor should run");
    let captured = isolated_cli::CliOutput::from_process_output(output);

    assert_eq!(captured.status_code, 0, "stderr: {}", captured.stderr);
    assert!(
        captured.stdout.contains("matched_servers=1")
            && captured.stdout.contains("matched_volumes=1")
            && captured.stdout.contains("dry_run=true"),
        "stdout: {}",
        captured.stdout
    );
    let log_parent = log.parent().expect("the log has a parent");
    let log_name = log.file_name().expect("the log has a file name");
    let calls = directory_for(log_parent)
        .read_to_string(log_name)
        .expect("the fake scw should have been called");
    assert!(calls.contains("instance server list"), "{calls}");
    for line in calls.lines() {
        assert!(
            !line.contains("delete") && !line.contains("detach-volume") && !line.contains(" stop "),
            "a dry run must not mutate resources: {calls}"
        );
    }
}
