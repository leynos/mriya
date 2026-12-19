//! Streaming and deadline-bounded command runners.

use std::{ffi::OsString, time::Instant};

use super::{command::CommandRunner, destination::CommandOutput, process::run_streaming};
use crate::sync::SyncError;

/// Command runner that streams subprocess stdout/stderr while capturing them.
#[derive(Clone, Debug, Default)]
pub struct StreamingCommandRunner;

impl CommandRunner for StreamingCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, None, None)
    }

    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, Some(deadline), None)
    }

    fn run_with_hidden_forwarded_stderr_line(
        &self,
        program: &str,
        args: &[OsString],
        protocol_line: &str,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, None, Some(protocol_line))
    }
}

/// Command runner that kills any child which outlives an absolute deadline.
///
/// The benchmark campaign uses this so a stalled `ssh` or `rsync` cannot hold
/// an attempt open past the lifetime its operator declared. The bound is
/// absolute rather than per call: every command the attempt runs shares the
/// deadline, so preparation, probes, synchronization and the workload together
/// cannot exceed it.
///
/// A caller may also supply its own per-call deadline through
/// [`CommandRunner::run_until`]. The runner then honours whichever deadline is
/// earlier, so a phase can tighten the attempt's budget but never extend it.
#[derive(Clone, Debug)]
pub struct DeadlineCommandRunner {
    /// Absolute time by which every child must finish.
    deadline: Instant,
}

impl DeadlineCommandRunner {
    /// Creates a runner whose children must finish before `deadline`.
    #[must_use]
    pub const fn new(deadline: Instant) -> Self { Self { deadline } }
}

impl CommandRunner for DeadlineCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, Some(self.deadline), None)
    }

    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, Some(self.deadline.min(deadline)), None)
    }

    fn run_with_hidden_forwarded_stderr_line(
        &self,
        program: &str,
        args: &[OsString],
        protocol_line: &str,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, Some(self.deadline), Some(protocol_line))
    }
}
