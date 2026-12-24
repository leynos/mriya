//! Git-backed working trees the comparison scenarios stage from.

use std::{io::Write as _, sync::Arc};

use tempfile::TempDir;

use super::test_helpers::{ArmSource, CompareTestError};

/// Runs Git in `directory`, returning trimmed standard output.
fn run_git(directory: &std::path::Path, args: &[&str]) -> Result<String, CompareTestError> {
    let mut command = std::process::Command::new("git");
    command.arg("-C").arg(directory).args(args);
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        command.env_remove(name);
    }
    let output = command.output().map_err(|err| {
        CompareTestError::Message(format!("git {} could not start: {err}", args.join(" ")))
    })?;
    if !output.status.success() {
        return Err(CompareTestError::Message(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Writes one file under a capability directory.
fn write_source_file(
    source: &cap_std::fs_utf8::Dir,
    name: &str,
    contents: &str,
) -> Result<(), CompareTestError> {
    let mut file = source.create(name).map_err(|err| {
        CompareTestError::Message(format!("the comparison source file {name}: {err}"))
    })?;
    file.write_all(contents.as_bytes())
        .map_err(|err| CompareTestError::Message(format!("the comparison source contents: {err}")))
}

/// Creates one Git-backed working tree for an arm.
fn git_arm_source(name: &str, contents: &str, dirty: bool) -> Result<ArmSource, CompareTestError> {
    let directory = TempDir::new().map_err(|err| {
        CompareTestError::Message(format!("a comparison source directory: {err}"))
    })?;
    let path = camino::Utf8Path::from_path(directory.path()).ok_or_else(|| {
        CompareTestError::Message(format!(
            "a comparison source path is not UTF-8: {}",
            directory.path().display()
        ))
    })?;
    let source = cap_std::fs_utf8::Dir::open_ambient_dir(path, cap_std::ambient_authority())
        .map_err(|err| {
            CompareTestError::Message(format!("the comparison source directory: {err}"))
        })?;
    write_source_file(&source, "value.txt", contents)?;
    run_git(directory.path(), &["init", "-q"])?;
    run_git(directory.path(), &["add", "-A"])?;
    run_git(
        directory.path(),
        &[
            "-c",
            "user.name=Compare Test",
            "-c",
            "user.email=compare@example.invalid",
            "commit",
            "--no-gpg-sign",
            "-q",
            "-m",
            "fixture",
        ],
    )?;
    let commit = run_git(directory.path(), &["rev-parse", "HEAD"])?;
    if dirty {
        write_source_file(&source, "dirty.txt", "uncommitted\n")?;
    }
    Ok(ArmSource {
        name: String::from(name),
        directory: Arc::new(directory),
        commit,
        dirty,
    })
}

/// Creates the two working trees every comparison stages from.
pub(super) fn arm_sources() -> Result<Vec<ArmSource>, CompareTestError> {
    Ok(vec![
        git_arm_source("baseline", "baseline contents\n", false)?,
        git_arm_source("candidate", "candidate contents\n", true)?,
    ])
}
