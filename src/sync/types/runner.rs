//! Streaming and deadline-bounded command runners.

use std::{ffi::OsString, time::Instant};

use super::{
    command::CommandRunner,
    destination::CommandOutput,
    process::{StreamingRequest, run_streaming},
};
use crate::sync::SyncError;

/// Default number of trailing bytes retained for each captured stream.
///
/// Streaming runners forward every byte to the process stream unchanged, but
/// retain only this many bytes per stream for the returned [`CommandOutput`].
/// Consumers that need complete output must check `stdout_truncated` and
/// `stderr_truncated` rather than assuming the capture is whole.
pub const DEFAULT_CAPTURE_LIMIT: usize = 1024 * 1024;

/// Command runner that streams subprocess stdout/stderr while capturing them.
///
/// The optional scope ties the runner's children to one cancellation channel,
/// so terminating one operation cannot stop a child another operation started.
///
/// Captured output is bounded to [`DEFAULT_CAPTURE_LIMIT`] trailing bytes per
/// stream unless a different limit is set with
/// [`StreamingCommandRunner::with_capture_limit`]. Truncation is reported on
/// [`CommandOutput::stdout_truncated`] and [`CommandOutput::stderr_truncated`].
#[derive(Clone, Debug)]
pub struct StreamingCommandRunner {
    /// Scope this runner's children register under.
    scope: Option<u64>,
    /// Maximum bytes retained for each stream.
    capture_limit: usize,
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
    /// terminate the child and the descendants it started. It retains
    /// [`DEFAULT_CAPTURE_LIMIT`] trailing bytes per stream.
    #[must_use]
    pub const fn new(scope: Option<u64>) -> Self {
        Self {
            scope,
            capture_limit: DEFAULT_CAPTURE_LIMIT,
        }
    }

    /// Sets the maximum number of trailing bytes retained for each stream.
    ///
    /// A limit of `0` retains nothing but still forwards every byte to the
    /// process stream; a limit of `usize::MAX` retains the whole stream.
    ///
    /// # Parameters
    /// - `capture_limit`: maximum trailing bytes retained for each stream.
    ///
    /// # Returns
    /// The runner configured with `capture_limit`.
    #[must_use]
    pub const fn with_capture_limit(mut self, capture_limit: usize) -> Self {
        self.capture_limit = capture_limit;
        self
    }
}

impl Default for StreamingCommandRunner {
    fn default() -> Self { Self::new(None) }
}

/// Deadline and forwarding choice for one streaming run.
#[derive(Clone, Copy, Debug)]
struct SpawnMode {
    /// Absolute deadline, when the run is bounded.
    deadline: Option<Instant>,
    /// Whether output is forwarded to the process streams.
    forward: bool,
}

impl SpawnMode {
    /// Builds a mode with `deadline` and `forward`.
    const fn new(deadline: Option<Instant>, forward: bool) -> Self { Self { deadline, forward } }
}

impl StreamingCommandRunner {
    /// Runs one child through the shared streaming path.
    fn spawn(
        &self,
        program: &str,
        args: &[OsString],
        mode: SpawnMode,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(StreamingRequest {
            program,
            args,
            deadline: mode.deadline,
            scope: self.scope,
            capture_limit: self.capture_limit,
            forward: mode.forward,
        })
    }
}

impl CommandRunner for StreamingCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.spawn(program, args, SpawnMode::new(None, true))
    }

    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        self.spawn(program, args, SpawnMode::new(Some(deadline), true))
    }

    fn run_captured(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.spawn(program, args, SpawnMode::new(None, false))
    }

    fn run_captured_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        self.spawn(program, args, SpawnMode::new(Some(deadline), false))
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
    /// Shared streaming runner that owns the capture limit and spawn path.
    streaming: StreamingCommandRunner,
}

impl DeadlineCommandRunner {
    /// Creates a runner whose children must finish before `deadline`.
    ///
    /// # Parameters
    /// - `deadline`: absolute time by which every child must finish.
    ///
    /// # Returns
    /// A runner with the deadline and [`DEFAULT_CAPTURE_LIMIT`] per stream.
    #[must_use]
    pub const fn new(deadline: Instant) -> Self {
        Self {
            deadline,
            streaming: StreamingCommandRunner::new(None),
        }
    }

    /// Sets the maximum number of trailing bytes retained for each stream.
    ///
    /// A limit of `0` retains nothing but still forwards every byte to the
    /// process stream; a limit of `usize::MAX` retains the whole stream.
    ///
    /// # Parameters
    /// - `capture_limit`: maximum trailing bytes retained for each stream.
    ///
    /// # Returns
    /// The runner configured with `capture_limit`.
    #[must_use]
    pub const fn with_capture_limit(mut self, capture_limit: usize) -> Self {
        self.streaming = self.streaming.with_capture_limit(capture_limit);
        self
    }
}

impl CommandRunner for DeadlineCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.streaming.run_until(program, args, self.deadline)
    }

    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        self.streaming
            .run_until(program, args, self.deadline.min(deadline))
    }

    fn run_captured(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.streaming
            .run_captured_until(program, args, self.deadline)
    }

    fn run_captured_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        self.streaming
            .run_captured_until(program, args, self.deadline.min(deadline))
    }
}
