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

/// One command and its absolute deadline for a tracked teardown run.
pub struct TrackedCommand<'a> {
    /// Program to execute.
    pub program: &'a str,
    /// Arguments passed to the program.
    pub args: &'a [OsString],
    /// Absolute deadline bounding the call.
    pub deadline: Instant,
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
    /// # Parameters
    ///
    /// - `command`: program, arguments, and optional per-command deadline.
    /// - `control`: shared run stop state and run deadline.
    ///
    /// # Returns
    ///
    /// The captured [`CommandOutput`] once the command finishes before its
    /// deadline and any recorded stop.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::DeadlineExceeded`] when the per-command
    /// `command.deadline` expires, and [`SyncError::Cancelled`] when `control`
    /// records a run stop or its deadline passes. The default delegates to
    /// [`CommandRunner::run_until`] and therefore reports only its failures.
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

    /// Runs `program` boundedly, publishing the child for forced exit.
    ///
    /// The control is used only to publish the active child registration so a
    /// repeated signal can terminate the pinned process group. Its recorded
    /// stop never cancels the call, which preserves the immunity of teardown
    /// commands to the first signal while a second signal may force exit.
    ///
    /// # Parameters
    ///
    /// - `call`: program, arguments, and absolute deadline bounding the call.
    /// - `control`: shared control whose active registration tracks the child.
    ///
    /// # Returns
    ///
    /// The captured [`CommandOutput`] when the command finishes before
    /// `deadline`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::DeadlineExceeded`] when the child is stopped at
    /// the deadline, or [`SyncError::Spawn`] when it cannot be started. The
    /// default delegates to [`CommandRunner::run_until`] for runners that do
    /// not track active children.
    fn run_until_tracked(
        &self,
        call: &TrackedCommand<'_>,
        _control: &RunControl,
    ) -> Result<CommandOutput, SyncError> {
        self.run_until(call.program, call.args, call.deadline)
    }
}
