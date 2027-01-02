//! A minimal isolated `mriya` invocation for binary-level tests.
//!
//! The child inherits no environment and receives temporary `HOME`,
//! `XDG_CONFIG_HOME`, `XDG_CONFIG_DIRS`, an empty configuration file and the
//! dummy Scaleway credentials, matching the isolation the CLI suites use.

// The module is shared by several suites; each uses only the items its
// scenarios need, so an item unused by one suite is not a defect there.
#![allow(
    dead_code,
    reason = "shared test helper; each suite uses only the items its scenarios need"
)]

use std::{io, process::Output};

use anyhow::Context as _;
use tempfile::{NamedTempFile, TempDir};

/// The image label the CLI uses when a scenario does not set one.
pub const DEFAULT_IMAGE_LABEL: &str = "Ubuntu 24.04 Noble Numbat";

const DUMMY_SECRET_KEY: &str = "dummy-secret";
const DUMMY_PROJECT_ID: &str = "11111111-2222-3333-4444-555555555555";

/// Captured result of one CLI invocation.
#[derive(Clone, Debug)]
pub struct CliOutput {
    /// Process exit status.
    pub status_code: i32,
    /// Captured standard output.
    pub stdout: String,
    /// Captured standard error.
    pub stderr: String,
}

impl CliOutput {
    /// Converts a completed child process into its captured result.
    pub fn from_process_output(output: Output) -> Self {
        let Output {
            status,
            stdout: raw_stdout,
            stderr: raw_stderr,
        } = output;
        Self {
            status_code: status.code().unwrap_or(1),
            stdout: String::from_utf8_lossy(&raw_stdout).into_owned(),
            stderr: String::from_utf8_lossy(&raw_stderr).into_owned(),
        }
    }
}

/// The temporary directories and empty configuration file for one run.
pub struct Isolation {
    working_directory: TempDir,
    home: TempDir,
    config_home: TempDir,
    config_dirs: TempDir,
    config_file: NamedTempFile,
}

impl Isolation {
    /// Creates every temporary location one run needs.
    pub fn create() -> io::Result<Self> {
        Ok(Self {
            working_directory: TempDir::new()?,
            home: TempDir::new()?,
            config_home: TempDir::new()?,
            config_dirs: TempDir::new()?,
            config_file: tempfile::Builder::new().suffix(".toml").tempfile()?,
        })
    }

    /// Points `command` at these locations and nowhere else.
    pub fn apply(&self, command: &mut assert_cmd::Command) {
        command
            .current_dir(self.working_directory.path())
            .env("HOME", self.home.path())
            .env("XDG_CONFIG_HOME", self.config_home.path())
            .env("XDG_CONFIG_DIRS", self.config_dirs.path())
            .env("MRIYA_CONFIG_PATH", self.config_file.path());
    }
}

/// Builds an isolated `mriya` command for `subcommand` with fixture defaults.
///
/// # Errors
///
/// Returns an error when the binary cannot be built or an isolation directory
/// cannot be created.
pub fn base_command(subcommand: &str) -> anyhow::Result<(assert_cmd::Command, Isolation)> {
    base_command_with(
        subcommand,
        super::test_constants::DEFAULT_INSTANCE_TYPE,
        DEFAULT_IMAGE_LABEL,
    )
}

/// Builds an isolated `mriya` command with supplied fixture defaults.
///
/// # Errors
///
/// Returns an error when the binary cannot be built or an isolation directory
/// cannot be created.
pub fn base_command_with(
    subcommand: &str,
    instance_type: &str,
    image: &str,
) -> anyhow::Result<(assert_cmd::Command, Isolation)> {
    let mut command = crate::test_binary::mriya_cmd()
        .map_err(|err| anyhow::anyhow!("failed to build the mriya binary: {err}"))?;
    let isolation = Isolation::create().context("failed to create isolation directories")?;
    command
        .env_clear()
        .env("SCW_SECRET_KEY", DUMMY_SECRET_KEY)
        .env("SCW_DEFAULT_PROJECT_ID", DUMMY_PROJECT_ID)
        .env("SCW_DEFAULT_INSTANCE_TYPE", instance_type)
        .env("SCW_DEFAULT_IMAGE", image)
        .arg(subcommand);
    isolation.apply(&mut command);
    Ok((command, isolation))
}
