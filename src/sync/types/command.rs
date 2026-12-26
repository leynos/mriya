//! The command runner port used by the sync layer.

use std::{ffi::OsString, time::Instant};

use super::destination::CommandOutput;
use crate::sync::SyncError;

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

    /// Runs `program` like [`CommandRunner::run`], hiding the first
    /// standard-error line equal to `protocol_line` from output forwarded to
    /// the user while keeping that line in the captured result.
    ///
    /// The default delegates to [`CommandRunner::run`]; only streaming runners
    /// forward output, and they override this to suppress the protocol line
    /// before it reaches the terminal. Keeping the line in the captured result
    /// lets the caller classify the protocol and remove only that first
    /// occurrence, preserving identical lines a workload prints afterwards.
    ///
    /// # Parameters
    ///
    /// - `program`: executable to run.
    /// - `args`: arguments passed to `program`.
    /// - `_protocol_line`: marker line to suppress from forwarded standard error; it is retained in
    ///   the captured result.
    ///
    /// # Returns
    ///
    /// The command's [`CommandOutput`], with the matching protocol line still
    /// present in captured standard error.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`CommandRunner::run`].
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let output = runner.run_with_hidden_forwarded_stderr_line(
    ///     "ssh",
    ///     &args,
    ///     "MRIYA_CACHE_GUARD=started:...",
    /// )?;
    /// assert!(output.stderr.contains("MRIYA_CACHE_GUARD=started:..."));
    /// ```
    fn run_with_hidden_forwarded_stderr_line(
        &self,
        program: &str,
        args: &[OsString],
        _protocol_line: &str,
    ) -> Result<CommandOutput, SyncError> {
        self.run(program, args)
    }
}
