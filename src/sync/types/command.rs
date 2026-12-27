//! The command runner port used by the sync layer.

use std::{ffi::OsString, time::Instant};

use super::destination::CommandOutput;
use crate::{run_control::RunControl, sync::SyncError};

/// One command and its optional deadline for a controlled run.
pub struct ControlledCommand<'a> {
    /// Program to execute.
    pub program: &'a str,
    /// Arguments passed to the program.
    pub args: &'a [OsString],
    /// Optional absolute deadline bounding the child.
    pub deadline: Option<Instant>,
}

/// Abstraction over command execution to support fakes in tests.
pub trait CommandRunner {
    /// Runs `program` with the given arguments, capturing stdout and stderr.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::Spawn`] if the command cannot be started.
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError>;

    /// Runs `program`, stopping it if it outlives `deadline`.
    ///
    /// The deadline is absolute and applies to this call alone. The provided
    /// default delegates to [`CommandRunner::run`] and ignores the deadline, so
    /// a runner that cannot bound its children still satisfies the contract.
    /// Callers must therefore treat a bounded wait as best effort for a runner
    /// they do not own, and the process-backed runners override this method
    /// with a real bound.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::Spawn`] if the command cannot be started, or
    /// [`SyncError::DeadlineExceeded`] when an overriding runner stops the
    /// child at the deadline.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A fake that ignores the bound still returns the command's result.
    /// let output = runner.run_until("ssh", &args, deadline)?;
    /// assert_eq!(output.code, Some(0));
    /// ```
    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        _deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        self.run(program, args)
    }

    /// Runs `program` under a shared run control.
    ///
    /// A process-backed runner stops the child and its descendants when the
    /// control records a stop or the deadline passes, and reports
    /// [`SyncError::Cancelled`]. The default delegates to [`CommandRunner::run_until`],
    /// so a fake that cannot observe cancellation keeps its existing
    /// behaviour.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`CommandRunner::run_until`], plus
    /// [`SyncError::Cancelled`] when the run control stops the child.
    fn run_controlled(
        &self,
        command: &ControlledCommand<'_>,
        _control: &RunControl,
    ) -> Result<CommandOutput, SyncError> {
        command.deadline.map_or_else(
            || self.run(command.program, command.args),
            |limit| self.run_until(command.program, command.args, limit),
        )
    }
}
