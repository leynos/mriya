//! Streaming and deadline-bounded command runners.

use std::{ffi::OsString, time::Instant};

use super::{
    command::CommandRunner,
    destination::CommandOutput,
    process::{StreamOptions, run_streaming},
};
use crate::sync::SyncError;

/// Command runner that streams subprocess stdout/stderr while capturing them.
///
/// The optional scope ties the runner's children to one cancellation channel,
/// so terminating one operation cannot stop a child another operation started.
///
/// A bounded child is isolated into its own process group by default, so the
/// deadline can stop every descendant. Isolation takes the child out of the
/// terminal's foreground group, though, so an interactive SSH session that
/// reads `/dev/tty` is stopped with `SIGTTIN`. A caller that allows
/// interactive authentication disables isolation and keeps only the
/// direct-child bound.
#[derive(Clone, Debug)]
pub struct StreamingCommandRunner {
    /// Scope this runner's children register under.
    scope: Option<u64>,
    /// Whether a child may be placed in its own process group.
    isolate_process_group: bool,
}

impl Default for StreamingCommandRunner {
    fn default() -> Self {
        Self {
            scope: None,
            isolate_process_group: true,
        }
    }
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
    pub const fn new(scope: Option<u64>) -> Self {
        Self {
            scope,
            isolate_process_group: true,
        }
    }

    /// Returns a runner that keeps children in the foreground group.
    ///
    /// Use this for a caller that may need to authenticate interactively, such
    /// as an `mriya init` probe while `ssh_batch_mode` is off.
    #[must_use]
    pub const fn without_process_group_isolation(mut self) -> Self {
        self.isolate_process_group = false;
        self
    }

    /// Builds the streaming options for one call.
    const fn options<'a>(
        &self,
        deadline: Option<Instant>,
        forward: bool,
        removed_env: &'a [&'a str],
    ) -> StreamOptions<'a> {
        StreamOptions {
            deadline,
            scope: self.scope,
            forward,
            removed_env,
            isolate_process_group: self.isolate_process_group,
        }
    }
}

impl CommandRunner for StreamingCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, self.options(None, true, &[]))
    }

    /// Runs the command without forwarding either stream.
    ///
    /// The host probe parses its output and must not print it, so this
    /// override keeps the same streaming capture machinery while staying
    /// quiet.
    fn run_captured(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, self.options(None, false, &[]))
    }

    fn run_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, self.options(None, true, removed))
    }

    fn run_captured_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, self.options(None, false, removed))
    }

    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, self.options(Some(deadline), true, &[]))
    }

    fn run_captured_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, self.options(Some(deadline), false, &[]))
    }

    fn supports_deadlines(&self) -> bool { true }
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
    /// Scope this runner's children register under.
    ///
    /// A scoped runner's children are also stopped when a signal terminates
    /// the cancellation channel for that scope, without reaching another
    /// operation's children.
    scope: Option<u64>,
    /// Whether a child is placed in its own process group.
    isolate_process_group: bool,
}

impl DeadlineCommandRunner {
    /// Creates a runner whose children must finish before `deadline`.
    ///
    /// The runner is unscoped until [`DeadlineCommandRunner::with_scope`]
    /// names a cancellation scope.
    #[must_use]
    pub const fn new(deadline: Instant) -> Self {
        Self {
            deadline,
            scope: None,
            isolate_process_group: true,
        }
    }

    /// Registers every child this runner spawns under `scope`.
    ///
    /// For example, a CLI run passes the scope of its cancellation channel so
    /// Ctrl-C stops the blocking `ssh` or `rsync` child as well as the phases
    /// that have not started yet.
    #[must_use]
    pub const fn with_scope(mut self, scope: Option<u64>) -> Self {
        self.scope = scope;
        self
    }

    /// Selects whether children get their own process group.
    ///
    /// Isolation lets the deadline stop every descendant, but it also takes
    /// the child out of the terminal's foreground group. An interactive SSH
    /// session that reads `/dev/tty`, such as a passphrase prompt, is then
    /// stopped with `SIGTTIN`; a caller that wants interactive authentication
    /// disables isolation and keeps only the direct-child bound.
    #[must_use]
    pub const fn with_process_group_isolation(mut self, isolate: bool) -> Self {
        self.isolate_process_group = isolate;
        self
    }

    /// Returns the earlier of this runner's deadline and `supplied`.
    fn bounded_deadline(&self, supplied: Option<Instant>) -> Instant {
        supplied.map_or(self.deadline, |deadline| self.deadline.min(deadline))
    }

    /// Builds the streaming options for one call under the runner's bound.
    fn options<'a>(
        &self,
        supplied: Option<Instant>,
        forward: bool,
        removed_env: &'a [&'a str],
    ) -> StreamOptions<'a> {
        StreamOptions {
            deadline: Some(self.bounded_deadline(supplied)),
            scope: self.scope,
            forward,
            removed_env,
            isolate_process_group: self.isolate_process_group,
        }
    }
}

impl CommandRunner for DeadlineCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, self.options(None, true, &[]))
    }

    fn run_captured(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, self.options(None, false, &[]))
    }

    fn run_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, self.options(None, true, removed))
    }

    fn run_captured_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, self.options(None, false, removed))
    }

    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, self.options(Some(deadline), true, &[]))
    }

    fn run_captured_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(program, args, self.options(Some(deadline), false, &[]))
    }

    fn supports_deadlines(&self) -> bool { true }
}
