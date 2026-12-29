//! Tests for the git command helper's failure reporting.

use camino::Utf8PathBuf;

use super::{super::ids::GitArguments, git_output_with_input};

#[test]
fn a_failing_git_command_with_stdin_reports_its_status() -> Result<(), String> {
    let temporary = tempfile::tempdir().map_err(|error| error.to_string())?;
    let directory = Utf8PathBuf::from_path_buf(temporary.path().to_path_buf())
        .map_err(|path| path.display().to_string())?;

    let error = git_output_with_input(
        &directory,
        &GitArguments(&["rev-parse", "--verify", "refs/heads/no-such-branch"]),
        "",
    )
    .expect_err("git must fail on a missing ref");

    assert!(error.contains("git rev-parse --verify"), "{error}");
    assert!(error.contains("failed"), "{error}");
    Ok(())
}
