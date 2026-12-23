//! The streaming command runner and its process-group choice.
//!
//! Kept in a child module so the forwarding machinery in the parent file stays
//! within the module line limit. The runner forwards a bounded child's output
//! while capturing it, and by default isolates a bounded child in its own
//! process group so the deadline can stop every descendant.

use std::{ffi::OsString, time::Instant};

use super::super::{CommandOutput, CommandRunner};
use crate::sync::SyncError;

/// Command runner that streams subprocess stdout/stderr while capturing them.
///
/// A bounded child is isolated into its own process group by default, so the
/// deadline can stop every descendant. Isolation takes the child out of the
/// terminal's foreground group, though, so an interactive SSH session that
/// reads `/dev/tty` is stopped with `SIGTTIN`. A caller that allows
/// interactive authentication disables isolation and keeps only the
/// direct-child bound.
#[derive(Clone, Debug)]
pub struct StreamingCommandRunner {
    /// Whether a bounded child is placed in its own process group.
    isolate_process_group: bool,
}

impl Default for StreamingCommandRunner {
    fn default() -> Self {
        Self {
            isolate_process_group: true,
        }
    }
}

impl StreamingCommandRunner {
    /// Returns a runner that keeps bounded children in the foreground group.
    ///
    /// Use this for a caller that may need to authenticate interactively, such
    /// as an `mriya init` probe while `ssh_batch_mode` is off.
    #[must_use]
    pub const fn without_process_group_isolation() -> Self {
        Self {
            isolate_process_group: false,
        }
    }

    /// Runs one child under the supplied stream options.
    fn execute(
        program: &str,
        args: &[OsString],
        options: crate::sync::types::deadline::StreamOptions<'_>,
    ) -> Result<CommandOutput, SyncError> {
        crate::sync::types::deadline::run_streaming(program, args, options)
    }

    /// Builds the options for one call, isolating the group only when bounded.
    const fn options<'a>(
        &self,
        deadline: Option<Instant>,
        forward: bool,
        removed: &'a [&'a str],
    ) -> crate::sync::types::deadline::StreamOptions<'a> {
        crate::sync::types::deadline::StreamOptions {
            deadline,
            forward,
            removed_env: removed,
            isolate_process_group: deadline.is_some() && self.isolate_process_group,
        }
    }
}

impl CommandRunner for StreamingCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, self.options(None, true, &[]))
    }

    /// Runs the command without forwarding either stream.
    ///
    /// The host probe parses its output and must not print it, so this
    /// override keeps the same streaming capture machinery while staying
    /// quiet.
    fn run_captured(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, self.options(None, false, &[]))
    }

    fn run_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, self.options(None, true, removed))
    }

    fn run_captured_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, self.options(None, false, removed))
    }

    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, self.options(Some(deadline), true, &[]))
    }

    fn run_captured_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, self.options(Some(deadline), false, &[]))
    }

    fn supports_deadlines(&self) -> bool { true }
}
