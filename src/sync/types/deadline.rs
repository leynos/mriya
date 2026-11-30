//! Deadline-bounded command execution.
//!
//! The deadline runner stops a child and its process group once the absolute
//! bound passes, while streaming its output when forwarding is enabled.

use std::{
    ffi::OsString,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::Instant,
};

use super::{
    CommandOutput,
    CommandRunner,
    streaming::{
        DEADLINE_POLL_INTERVAL,
        FORWARDER_CLEANUP_GRACE,
        ForwarderWait,
        forward_stream,
        join_forwarder,
    },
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
}

impl DeadlineCommandRunner {
    /// Creates a runner whose children must finish before `deadline`.
    #[must_use]
    pub const fn new(deadline: Instant) -> Self { Self { deadline } }
}

impl DeadlineCommandRunner {
    /// Runs one child under this runner's deadline and stream policy.
    fn execute(
        &self,
        program: &str,
        args: &[OsString],
        policy: RunPolicy<'_>,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(
            program,
            args,
            StreamOptions {
                deadline: Some(self.deadline),
                forward: policy.forward,
                removed_env: policy.removed_env,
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
    } = options;
    if deadline.is_some_and(|limit| Instant::now() >= limit) {
        return Err(SyncError::DeadlineExceeded {
            program: program.to_owned(),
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
    // descendants it started rather than only the direct child.
    #[cfg(unix)]
    if deadline.is_some() {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|err| spawn_error(program, &err))?;
    let group = deadline.map(|_| child.id());

    let stdout_handle = child
        .stdout
        .take()
        .map(|stdout| forward_stream(stdout, false, program, forward));
    let stderr_handle = child
        .stderr
        .take()
        .map(|stderr| forward_stream(stderr, true, program, forward));

    let status = match deadline {
        Some(limit) => wait_bounded(&mut child, limit, program, group)?,
        None => child.wait().map_err(|err| spawn_error(program, &err))?,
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

/// Waits for `child`, killing it once `deadline` passes.
///
/// A child that exits between the status check and the kill is harmless: the
/// deadline has already passed, so the caller would discard the result anyway.
fn wait_bounded(
    child: &mut Child,
    deadline: Instant,
    program: &str,
    group: Option<u32>,
) -> Result<ExitStatus, SyncError> {
    loop {
        if let Some(status) = child.try_wait().map_err(|err| spawn_error(program, &err))? {
            if Instant::now() < deadline {
                return Ok(status);
            }
            kill_tree(child, group);
            return Err(SyncError::DeadlineExceeded {
                program: program.to_owned(),
            });
        }
        let now = Instant::now();
        if now >= deadline {
            kill_tree(child, group);
            return Err(SyncError::DeadlineExceeded {
                program: program.to_owned(),
            });
        }
        thread::sleep((deadline - now).min(DEADLINE_POLL_INTERVAL));
    }
}

/// Stops a bounded child and every descendant that stayed in its group.
fn kill_tree(child: &mut Child, group: Option<u32>) {
    kill_group(group);
    child.kill().ok();
    // A child stuck in uninterruptible I/O may not exit immediately. Wait
    // only briefly, then return: blocking the caller would defeat the
    // deadline, and the process's exit reaps any remaining zombie.
    let deadline = Instant::now() + FORWARDER_CLEANUP_GRACE;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => thread::sleep(DEADLINE_POLL_INTERVAL),
        }
    }
}
/// Sends `SIGKILL` to the process group `group`, when one was created.
#[cfg(unix)]
pub(super) fn kill_group(group: Option<u32>) {
    let Some(pgid) = group else {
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
