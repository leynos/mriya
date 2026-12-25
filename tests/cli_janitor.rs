//! Binary-level tests for the `mriya-janitor` CLI.

use assert_cmd::cargo::cargo_bin_cmd;
use tempfile::TempDir;

/// Captures the status, stdout and stderr of one janitor invocation.
struct Captured {
    /// Process exit status.
    status_code: i32,
    /// Standard output text.
    stdout: String,
    /// Standard error text.
    stderr: String,
}

impl Captured {
    /// Converts a completed child process into its captured result.
    fn from_output(output: &std::process::Output) -> Self {
        Self {
            status_code: output.status.code().unwrap_or(1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }
}

/// Runs `mriya-janitor` in `working_directory` with a cleared environment.
fn run_janitor(working_directory: &TempDir, args: &[&str]) -> Captured {
    let mut command = cargo_bin_cmd!("mriya-janitor");
    command
        .env_clear()
        .current_dir(working_directory.path())
        .args(args);
    let output = command.output().expect("the janitor should run");
    Captured::from_output(&output)
}

#[test]
fn janitor_default_mode_requires_a_test_run_id() {
    let directory = TempDir::new().expect("a temporary directory");

    let captured = run_janitor(&directory, &["--project-id", "project", "--scw-bin", "scw"]);

    assert_eq!(captured.status_code, 2, "stderr: {}", captured.stderr);
    assert!(
        captured.stderr.contains("--test-run-id"),
        "stderr: {}",
        captured.stderr
    );
    assert!(
        captured.stderr.contains("required"),
        "stderr: {}",
        captured.stderr
    );
}

// The dry-run fixture relies on `/bin/sh` and Unix executable modes, so it
// is compiled only where those exist.
#[cfg(unix)]
mod unix {
    //! Dry-run scenarios backed by a fake shell script.

    use std::io::Write as _;

    use camino::{Utf8Path, Utf8PathBuf};
    use cap_std::fs::PermissionsExt as _;
    use tempfile::TempDir;

    use super::run_janitor;

    /// Opens a temporary directory through a capability handle.
    fn directory_for(path: &Utf8Path) -> cap_std::fs_utf8::Dir {
        cap_std::fs_utf8::Dir::open_ambient_dir(path, cap_std::ambient_authority())
            .expect("the temporary directory should open")
    }

    /// Writes a fake `scw` binary that logs every invocation and returns dry-run
    /// fixtures for an expired server and an expired orphan volume.
    fn fake_scw(directory: &Utf8Path) -> (Utf8PathBuf, Utf8PathBuf) {
        let log = directory.join("scw-calls.log");
        let script_path = directory.join("scw");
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
        let handle = directory_for(directory);
        let mut script_file = handle
            .create("scw")
            .expect("the fake scw script should be created");
        script_file
            .write_all(script.as_bytes())
            .expect("the fake scw script should be written");
        handle
            .set_permissions("scw", cap_std::fs::Permissions::from_mode(0o755))
            .expect("the fake scw script should be executable");
        (script_path, log)
    }

    #[test]
    fn janitor_expired_dry_run_issues_no_delete_command() {
        let directory = TempDir::new().expect("a temporary directory");
        let directory_path = Utf8Path::from_path(directory.path()).expect("a UTF-8 path");
        let (script, log) = fake_scw(directory_path);

        let captured = run_janitor(
            &directory,
            &[
                "--project-id",
                "project",
                "--scw-bin",
                script.as_str(),
                "--expired",
                "--dry-run",
            ],
        );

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
                !line.contains("delete")
                    && !line.contains("detach-volume")
                    && !line.contains(" stop "),
                "a dry run must not mutate resources: {calls}"
            );
        }
    }
}
