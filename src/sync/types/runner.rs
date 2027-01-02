//! Streaming and deadline-bounded command runners.

use std::{ffi::OsString, time::Instant};

use super::{
    command::CommandRunner,
    destination::CommandOutput,
    process::{StreamingRequest, run_streaming, run_streaming_controlled, run_streaming_tracked},
};
use crate::sync::SyncError;

/// Command runner that streams subprocess stdout/stderr while capturing them.
///
/// The optional scope ties the runner's children to one cancellation channel,
/// so terminating one operation cannot stop a child another operation started.
#[derive(Clone, Debug, Default)]
pub struct StreamingCommandRunner {
    /// Scope this runner's children register under.
    scope: Option<u64>,
}

impl StreamingCommandRunner {
    /// Creates a runner whose children belong to `scope`.
    ///
    /// # Parameters
    ///
    /// - `scope`: the cancellation scope to register children under. `None` makes this an unscoped
    ///   runner, which `kill_active_children` reaches only when called with `None`.
    ///
    /// # Returns
    ///
    /// A runner that registers every child it spawns, so a signal can
    /// terminate the child and the descendants it started.
    #[must_use]
    pub const fn new(scope: Option<u64>) -> Self { Self { scope } }
}

impl CommandRunner for StreamingCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, None, self.scope)
    }

    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, Some(deadline), self.scope)
    }

    fn run_controlled(
        &self,
        command: &super::ControlledCommand<'_>,
        control: &crate::run_control::RunControl,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming_controlled(command, self.scope, control)
    }

    fn run_until_tracked(
        &self,
        call: &super::TrackedCommand<'_>,
        control: &crate::run_control::RunControl,
    ) -> Result<CommandOutput, SyncError> {
        run_tracked(call, call.deadline, self.scope, control)
    }
}

/// Runs one tracked command with the caller's deadline and scope.
///
/// Both runners share this entry so the tracked request shape cannot drift
/// between them.
fn run_tracked(
    call: &super::TrackedCommand<'_>,
    bound: Instant,
    scope: Option<u64>,
    control: &crate::run_control::RunControl,
) -> Result<CommandOutput, SyncError> {
    run_streaming_tracked(
        StreamingRequest {
            program: call.program,
            args: call.args,
            deadline: Some(bound),
            scope,
        },
        Some(control),
    )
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

    fn run_controlled(
        &self,
        command: &super::ControlledCommand<'_>,
        control: &crate::run_control::RunControl,
    ) -> Result<CommandOutput, SyncError> {
        let bound = command
            .deadline
            .map_or(self.deadline, |call| self.deadline.min(call));
        let bounded = super::ControlledCommand {
            program: command.program,
            args: command.args,
            deadline: Some(bound),
        };
        run_streaming_controlled(&bounded, None, control)
    }

    fn run_until_tracked(
        &self,
        call: &super::TrackedCommand<'_>,
        control: &crate::run_control::RunControl,
    ) -> Result<CommandOutput, SyncError> {
        run_tracked(call, self.deadline.min(call.deadline), None, control)
    }
}
