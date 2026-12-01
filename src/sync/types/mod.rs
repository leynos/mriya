//! Core sync types and command runner abstraction.

use std::{ffi::OsString, process::Command};

use camino::Utf8PathBuf;

use crate::sync::SyncError;

mod deadline;
mod streaming;

pub use deadline::DeadlineCommandRunner;
pub use streaming::StreamingCommandRunner;

/// Target for rsync either on a remote host or locally (used for tests).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SyncDestination {
    /// Remote sync target.
    Remote {
        /// User used to authenticate via SSH.
        user: String,
        /// Hostname or IPv4 address.
        host: String,
        /// SSH port exposed by the instance.
        port: u16,
        /// Path on the remote machine that receives files.
        path: Utf8PathBuf,
    },
    /// Local path used for behavioural tests and dry-runs.
    Local {
        /// Destination path for the synchronized content.
        path: Utf8PathBuf,
    },
}

/// Output captured from a remote command executed over SSH.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteCommandOutput {
    /// Exit code reported by the remote command (`None` when the process exits
    /// without an exit status, for example after being killed by a signal).
    pub exit_code: Option<i32>,
    /// Captured standard output stream.
    pub stdout: String,
    /// Captured standard error stream.
    pub stderr: String,
    /// How the guest-side deadline wrapper ended.
    ///
    /// The wrapper's own result is captured separately from the workload's
    /// status, so a workload that exits with the wrapper's sentinel status or
    /// prints its marker text is still recorded as a workload exit.
    pub wrapper: WrapperOutcome,
}

/// Result of running an external command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandOutput {
    /// Exit code reported by the process, if available.
    pub code: Option<i32>,
    /// Captured standard output.
    pub stdout: String,
    /// Captured standard error.
    pub stderr: String,
}

impl CommandOutput {
    /// Returns `true` when the exit code equals zero.
    #[must_use]
    pub const fn is_success(&self) -> bool { matches!(self.code, Some(0)) }
}

/// How the guest-side deadline wrapper itself ended.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WrapperOutcome {
    /// The wrapper ran the workload; `exit_code` is the workload's status.
    #[default]
    WorkloadFinished,
    /// `timeout` stopped the workload at the deadline.
    DeadlineExceeded,
    /// The wrapper could not run the workload at all.
    WrapperFailed,
}

/// Abstraction over command execution to support fakes in tests.
pub trait CommandRunner {
    /// Runs `program` with the given arguments, capturing stdout and stderr.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::Spawn`] if the command cannot be started.
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError>;

    /// Runs `program` and captures its output without forwarding it.
    ///
    /// The default delegates to [`CommandRunner::run`], which is already quiet
    /// for a capturing runner. A streaming runner overrides this so a probe
    /// whose output is parsed rather than shown does not leak into the
    /// operator's terminal.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`CommandRunner::run`].
    fn run_captured(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.run(program, args)
    }

    /// Runs `program` after removing `removed` from the child's environment.
    ///
    /// The default delegates to [`CommandRunner::run`]; a runner that can set
    /// the child environment overrides it. This lets a Git probe avoid
    /// inherited `GIT_DIR`/`GIT_WORK_TREE` selectors without changing the
    /// parent process environment.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`CommandRunner::run`].
    fn run_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        let _ = removed;
        self.run(program, args)
    }

    /// Runs `program` quietly after removing `removed` from its environment.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`CommandRunner::run_captured`].
    fn run_captured_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        let _ = removed;
        self.run_captured(program, args)
    }
}

/// Real command runner that shells out to the host operating system.
#[derive(Clone, Debug, Default)]
pub struct ProcessCommandRunner;

impl CommandRunner for ProcessCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.run_with_env(program, args, &[])
    }

    fn run_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        let mut command = Command::new(program);
        command.args(args);
        for name in removed {
            command.env_remove(name);
        }
        let output = command.output().map_err(|err| SyncError::Spawn {
            program: program.to_owned(),
            message: err.to_string(),
        })?;

        Ok(CommandOutput {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn run_captured_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        // `run_with_env` already captures rather than forwarding, so this
        // keeps the removal list that the default method would discard.
        self.run_with_env(program, args, removed)
    }
}
