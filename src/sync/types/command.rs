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
    /// The default delegates to [`CommandRunner::run_with_env`], so a runner
    /// that removes the selectors there keeps doing so for a captured call.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`CommandRunner::run_with_env`].
    fn run_captured_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        self.run_with_env(program, args, removed)
    }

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

    /// Reports whether the bounded methods really stop a child at its deadline.
    ///
    /// The default is `false`, because the default [`CommandRunner::run_until`]
    /// ignores the deadline. A runner that overrides `run_until` and
    /// `run_captured_until` to stop its children reports `true`, which lets a
    /// bounded transfer refuse a runner that would otherwise let the transfer
    /// run past the comparison's lifetime.
    fn supports_deadlines(&self) -> bool { false }

    /// Runs `program` quietly, stopping it if it outlives `deadline`.
    ///
    /// The default delegates to [`CommandRunner::run_captured`]. A runner that
    /// can bound its children overrides it so the quiet call keeps the bound.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`CommandRunner::run_until`].
    fn run_captured_until(
        &self,
        program: &str,
        args: &[OsString],
        _deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        self.run_captured(program, args)
    }
}
