//! Shared temporary Git repository fixtures for campaign tests.
//!
//! The tree-pin and measurement tests each need a committed checkout on a
//! temporary directory. Building that checkout in one fallible fixture keeps
//! the setup out of test bodies and lets each test receive the directory path
//! and its capability handle through `rstest`.

use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};

/// A committed temporary repository and the directory that owns it.
#[derive(Debug)]
pub(crate) struct TestRepository {
    /// Keeps the temporary directory alive for the test's lifetime.
    _temporary: tempfile::TempDir,
    /// The UTF-8 path of the repository root.
    directory: Utf8PathBuf,
    /// Capability handle rooted at `directory`.
    handle: Dir,
}

impl TestRepository {
    /// Returns the repository root as a UTF-8 path.
    pub(crate) fn path(&self) -> &Utf8PathBuf { &self.directory }

    /// Returns the capability handle rooted at the repository.
    pub(crate) fn dir(&self) -> &Dir { &self.handle }
}

/// Runs git in `directory`, returning an error when git cannot start or exits
/// non-zero.
pub(crate) fn git(directory: &camino::Utf8Path, args: &[&str]) -> Result<(), String> {
    let status = std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.test"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", directory.as_str())
        .status()
        .map_err(|error| format!("git {args:?} failed to start: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("git {args:?} failed: {status}"))
    }
}

impl TestRepository {
    /// Builds a committed repository inside `temporary`.
    ///
    /// # Errors
    ///
    /// Returns a message when the directory cannot be opened, the initial file
    /// cannot be written, or one of the git setup commands fails.
    fn from_temporary(temporary: tempfile::TempDir) -> Result<Self, String> {
        let directory = Utf8PathBuf::from_path_buf(temporary.path().to_path_buf())
            .map_err(|path| path.display().to_string())?;
        let handle = Dir::open_ambient_dir(&directory, ambient_authority())
            .map_err(|error| error.to_string())?;
        handle
            .write("README.md", "hello")
            .map_err(|error| error.to_string())?;
        git(&directory, &["init", "-q"])?;
        git(&directory, &["add", "."])?;
        git(&directory, &["commit", "-q", "-m", "initial"])?;
        Ok(Self {
            _temporary: temporary,
            directory,
            handle,
        })
    }
}

/// Fallible `rstest` fixture returning a committed temporary repository.
///
/// # Errors
///
/// Returns a message when the temporary directory cannot be created or opened,
/// the initial file cannot be written, or one of the git setup commands fails.
#[rstest::fixture]
pub(crate) fn repository() -> Result<TestRepository, String> {
    let temporary = tempfile::tempdir().map_err(|error| error.to_string())?;
    TestRepository::from_temporary(temporary)
}
