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

    /// Runs `program` without forwarding its output to the process streams.
    ///
    /// Collection commands and transfers must capture their output without
    /// writing it to the workload's stdout or stderr, so a caller reading the
    /// process streams sees only what the workload produced. Because this port
    /// cannot tell whether [`CommandRunner::run`] forwards output, the provided
    /// default refuses the call with [`SyncError::CaptureOnlyUnsupported`]
    /// rather than risk leaking internal collection output. A custom runner
    /// whose `run` already captures without forwarding must override this
    /// method explicitly; the built-in runners override it to select their
    /// non-forwarding path.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::CaptureOnlyUnsupported`] when the runner relies on
    /// the default, or the same errors as [`CommandRunner::run`] when the
    /// runner overrides it.
    fn run_captured(&self, program: &str, _args: &[OsString]) -> Result<CommandOutput, SyncError> {
        Err(SyncError::CaptureOnlyUnsupported {
            program: program.to_owned(),
        })
    }

    /// Runs `program` without forwarding output, stopping it at `deadline`.
    ///
    /// The deadline has the same absolute meaning as
    /// [`CommandRunner::run_until`]. The provided default delegates to
    /// [`CommandRunner::run_captured`], so a runner that supports capture-only
    /// output without forwarding also supports a best-effort bound; a runner
    /// that enforces deadlines should override this method and keep the earlier
    /// of its own bound and `deadline`. A runner that relies on the defaults
    /// receives [`SyncError::CaptureOnlyUnsupported`] and must not execute the
    /// command.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::CaptureOnlyUnsupported`] when the runner relies on
    /// the default, or the same errors as [`CommandRunner::run_until`] when the
    /// runner overrides it.
    fn run_captured_until(
        &self,
        program: &str,
        args: &[OsString],
        _deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        self.run_captured(program, args)
    }
}
