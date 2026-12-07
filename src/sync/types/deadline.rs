//! Deadline-bounded command execution.
//!
//! The deadline runner stops a child and its process group once the absolute
//! bound passes, while streaming its output when forwarding is enabled.

use std::{
    ffi::OsString,
    process::{Command, Stdio},
    time::Instant,
};

use super::{
    CommandOutput,
    CommandRunner,
    streaming::{ForwarderWait, forward_stream, join_forwarder},
    waiter::wait_bounded,
};
use crate::sync::SyncError;

/// Command runner that kills any child which outlives an absolute deadline.
///
/// The benchmark campaign uses this so a stalled `ssh` or `rsync` cannot hold
/// an attempt open past the lifetime its operator declared. The bound is
/// absolute rather than per call: every command the attempt runs shares the
/// deadline, so preparation, probes, synchronization and the workload together
/// cannot exceed it.
#[derive(Clone, Debug)]
pub struct DeadlineCommandRunner {
    /// Absolute time by which every child must finish.
    deadline: Instant,
    /// Whether children are placed in their own process group.
    isolate_process_group: bool,
}

impl DeadlineCommandRunner {
    /// Creates a runner whose children must finish before `deadline`.
    #[must_use]
    pub const fn new(deadline: Instant) -> Self {
        Self {
            deadline,
            isolate_process_group: true,
        }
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
}

impl DeadlineCommandRunner {
    /// Runs one child under this runner's deadline and stream policy.
    fn execute(
        &self,
        program: &str,
        args: &[OsString],
        policy: RunPolicy<'_>,
    ) -> Result<CommandOutput, SyncError> {
        self.execute_at(program, args, policy, self.deadline)
    }

    /// Runs one child under `deadline` and the supplied stream policy.
    fn execute_at(
        &self,
        program: &str,
        args: &[OsString],
        policy: RunPolicy<'_>,
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(
            program,
            args,
            StreamOptions {
                deadline: Some(deadline),
                forward: policy.forward,
                removed_env: policy.removed_env,
                isolate_process_group: self.isolate_process_group,
            },
        )
    }
}

/// The stream policy of one call, without the runner's own deadline.
#[derive(Clone, Copy)]
struct RunPolicy<'a> {
    /// Whether to forward captured bytes to this process's streams.
    forward: bool,
    /// Environment variables removed from the child.
    removed_env: &'a [&'a str],
}

impl<'a> RunPolicy<'a> {
    /// Forwards output and removes nothing from the child's environment.
    const fn forwarding() -> Self {
        Self {
            forward: true,
            removed_env: &[],
        }
    }

    /// Captures output and removes nothing from the child's environment.
    const fn capturing() -> Self {
        Self {
            forward: false,
            removed_env: &[],
        }
    }

    /// Forwards output after removing `removed` from the child's environment.
    const fn forwarding_without(removed: &'a [&'a str]) -> Self {
        Self {
            forward: true,
            removed_env: removed,
        }
    }

    /// Captures output after removing `removed` from the child's environment.
    const fn capturing_without(removed: &'a [&'a str]) -> Self {
        Self {
            forward: false,
            removed_env: removed,
        }
    }
}

impl CommandRunner for DeadlineCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.execute(program, args, RunPolicy::forwarding())
    }

    fn run_captured(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.execute(program, args, RunPolicy::capturing())
    }

    fn run_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        self.execute(program, args, RunPolicy::forwarding_without(removed))
    }

    fn run_captured_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        self.execute(program, args, RunPolicy::capturing_without(removed))
    }

    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        self.execute_at(
            program,
            args,
            RunPolicy::forwarding(),
            self.deadline.min(deadline),
        )
    }

    fn run_captured_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        self.execute_at(
            program,
            args,
            RunPolicy::capturing(),
            self.deadline.min(deadline),
        )
    }
}

/// Runs a child, forwarding its streams, and waits for it.
///
/// With a deadline, the child is killed once the deadline passes, so the wait
/// cannot outlive the caller's budget even when the child never exits. The
/// bound is checked before spawning as well, so a phase that has already spent
/// its budget starts no process at all.
/// The optional bounds and forwarding policy of one streamed command.
#[derive(Clone, Copy)]
pub(super) struct StreamOptions<'a> {
    /// Absolute deadline, when one applies.
    pub(super) deadline: Option<Instant>,
    /// Whether to forward captured bytes to this process's streams.
    pub(super) forward: bool,
    /// Environment variables removed from the child.
    pub(super) removed_env: &'a [&'a str],
    /// Whether the child gets its own process group.
    pub(super) isolate_process_group: bool,
}

/// Runs one child with the supplied deadline, forwarding and environment.
pub(super) fn run_streaming(
    program: &str,
    args: &[OsString],
    options: StreamOptions<'_>,
) -> Result<CommandOutput, SyncError> {
    let StreamOptions {
        deadline,
        forward,
        removed_env,
        isolate_process_group,
    } = options;
    if deadline.is_some_and(|limit| Instant::now() >= limit) {
        return Err(SyncError::DeadlineExceeded {
            program: program.to_owned(),
            stop_note: String::new(),
        });
    }
    let mut command = Command::new(program);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in removed_env {
        command.env_remove(name);
    }
    // A bounded command gets its own process group, so a timeout can stop the
    // descendants it started rather than only the direct child. Interactive
    // sessions keep the foreground group so SSH can read the terminal.
    let isolated = deadline.is_some() && isolate_process_group;
    #[cfg(unix)]
    if isolated {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|err| spawn_error(program, &err))?;
    let group = isolated.then(|| child.id());

    let stdout_handle = child
        .stdout
        .take()
        .map(|stdout| forward_stream(stdout, false, program, forward));
    let stderr_handle = child
        .stderr
        .take()
        .map(|stderr| forward_stream(stderr, true, program, forward));

    let status = if let Some(limit) = deadline {
        wait_bounded(child, limit, program, group)?
    } else {
        child.wait().map_err(|err| spawn_error(program, &err))?
    };

    let stdout = join_forwarder(
        stdout_handle,
        &ForwarderWait {
            program,
            stream_name: "stdout",
            deadline,
            group,
        },
    )?;
    let stderr = join_forwarder(
        stderr_handle,
        &ForwarderWait {
            program,
            stream_name: "stderr",
            deadline,
            group,
        },
    )?;

    Ok(CommandOutput {
        code: status.code(),
        stdout,
        stderr,
    })
}

/// Stops a bounded child and every descendant that stayed in its group.
///
/// The waiter thread owns the `Child` and reaps it, so this signals the
/// process directly rather than through `Child::kill`.
pub(super) fn kill_tree(pid: u32, group: Option<u32>) {
    kill_group(group);
    kill_process(pid);
}

/// Returns `id` only when it names one ordinary process or process group.
///
/// `/usr/bin/kill` reads its argument as a signed 32-bit value, so an id
/// above `i32::MAX` wraps negative: `4294967295` becomes `-1`, which signals
/// every process the user owns. `0` names the caller's own process group, and
/// `1` is init, or, as the group `-1`, again every process. Refuse all of
/// these, so a stray or placeholder id can never widen a kill beyond the
/// child it was meant for.
#[cfg(unix)]
fn signal_target(id: u32) -> Option<u32> {
    (id > 1 && i32::try_from(id).is_ok()).then_some(id)
}

/// Sends an immediate termination signal to one process.
#[cfg(unix)]
fn kill_process(pid: u32) {
    let Some(pid) = signal_target(pid) else {
        return;
    };
    Command::new("kill")
        .arg("-KILL")
        .arg(pid.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok();
}

/// Terminates one process and its descendants on Windows.
#[cfg(windows)]
fn kill_process(pid: u32) {
    Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok();
}

/// No portable way to signal a process the standard library does not own.
#[cfg(not(any(unix, windows)))]
fn kill_process(_pid: u32) {}
/// Sends `SIGKILL` to the process group `group`, when one was created.
#[cfg(unix)]
pub(super) fn kill_group(group: Option<u32>) {
    let Some(pgid) = group.and_then(signal_target) else {
        return;
    };
    // `kill -KILL -<pgid>` stops the whole group, including pipe holders.
    Command::new("kill")
        .arg("-KILL")
        .arg(format!("-{pgid}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok();
}

/// Non-Unix builds cannot create a process group here, so no group is killed.
#[cfg(not(unix))]
pub(super) fn kill_group(_group: Option<u32>) {}

/// Builds the error a failed spawn or wait reports.
fn spawn_error(program: &str, err: &std::io::Error) -> SyncError {
    SyncError::Spawn {
        program: program.to_owned(),
        message: err.to_string(),
    }
}
