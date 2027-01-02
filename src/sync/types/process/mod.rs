//! Process-backed command execution and its polling helpers.
//!
//! The stream-forwarding machinery lives in [`forwarding`] and the rules for
//! composing a finished child's status with its captured streams live in
//! [`result`], so this module stays focused on spawning, bounding and stopping
//! the child process.

use std::{
    ffi::OsString,
    process::{Command, Stdio},
    thread,
    time::Instant,
};

use super::{command::CommandRunner, destination::CommandOutput, runner::DEFAULT_CAPTURE_LIMIT};
#[cfg(unix)]
use crate::sync::registry::should_isolate_group;
use crate::sync::{
    SyncError,
    registry::{
        Registration,
        complete_registered_child,
        register_child,
        terminate_registered_child,
    },
};

mod forwarding;
mod group_stop;
mod result;
mod wait;

#[cfg(test)]
pub(super) use result::collect_output;
pub(super) use result::{RunResultParts, compose_run_result};
#[cfg(test)]
use wait::wait_error;
pub(super) use wait::{DEADLINE_POLL_INTERVAL, completed_in_time};
use wait::{
    ProcessStream,
    StopCallback,
    run_captured,
    spawn_error,
    wait_for_child,
    wait_for_output,
};
#[cfg(test)]
mod process_tests;
#[cfg(all(test, unix))]
mod signal_tests;

#[cfg(test)]
pub(super) use forwarding::wait_for_forwarder;
pub(super) use forwarding::{CaptureOutcome, ForwarderWait, forward_stream, join_forwarder};
#[cfg(unix)]
pub(in crate::sync) use group_stop::GROUP_UNREAPED_WARNING;
#[cfg(all(test, unix))]
pub(in crate::sync) use group_stop::stop_tree;
pub(in crate::sync) use group_stop::{LEADER_IDENTITY_LOST_WARNING, StopOutcome, kill_tree};

/// Real command runner that shells out to the host operating system.
#[derive(Clone, Debug, Default)]
pub struct ProcessCommandRunner;

impl CommandRunner for ProcessCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = run_captured(program, &mut command, wait_for_output)?;

        Ok(CommandOutput {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            stdout_truncated: false,
            stderr_truncated: false,
        })
    }

    /// A bounded call uses the same streaming, process-group machinery as
    /// `StreamingCommandRunner`, so the child's output is forwarded while it
    /// runs and the whole group is stopped at the deadline.
    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(bounded_request(program, args, deadline, true))
    }

    /// A plain `run` already captures without forwarding, so capture-only
    /// execution delegates to it explicitly.
    fn run_captured(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.run(program, args)
    }

    /// A bounded capture-only call uses the same process-group machinery but
    /// discards output instead of forwarding it to this process's streams.
    fn run_captured_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        run_streaming(bounded_request(program, args, deadline, false))
    }
}

/// What a streaming run executes.
#[derive(Clone, Copy)]
pub(super) struct StreamingRequest<'a> {
    /// Program to execute.
    pub(super) program: &'a str,
    /// Arguments passed to the program.
    pub(super) args: &'a [OsString],
    /// Optional deadline bounding the run.
    pub(super) deadline: Option<Instant>,
    /// Operation scope whose cancellation may terminate the child.
    pub(super) scope: Option<u64>,
    /// Maximum bytes retained for each captured stream.
    pub(super) capture_limit: usize,
    /// Whether each chunk is forwarded to this process's matching stream.
    pub(super) forward: bool,
}

/// Builds a bounded streaming request with no cancellation scope.
const fn bounded_request<'a>(
    program: &'a str,
    args: &'a [OsString],
    deadline: Instant,
    forward: bool,
) -> StreamingRequest<'a> {
    StreamingRequest {
        program,
        args,
        deadline: Some(deadline),
        scope: None,
        capture_limit: DEFAULT_CAPTURE_LIMIT,
        forward,
    }
}

/// Runs a child, forwarding its streams, and waits for it.
///
/// With a deadline, the child is killed once the deadline passes, so the wait
/// cannot outlive the caller's budget even when the child never exits. The
/// bound is checked before spawning as well, so a phase that has already spent
/// its budget starts no process at all.
pub(super) fn run_streaming(request: StreamingRequest<'_>) -> Result<CommandOutput, SyncError> {
    run_streaming_with_stop(request, &terminate_registered_child)
}

/// [`run_streaming`] with the deadline stop supplied by the caller.
///
/// Tests inject a stop that fails without reaping the leader, so the
/// registration-retention path after the runner returns is exercised
/// deterministically without relying on a real failed signal.
fn run_streaming_with_stop(
    request: StreamingRequest<'_>,
    stop: StopCallback<'_>,
) -> Result<CommandOutput, SyncError> {
    let StreamingRequest {
        program,
        args,
        deadline,
        scope,
        capture_limit,
        forward,
    } = request;
    ensure_before_deadline(program, deadline)?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    request_spawn_pidfd(&mut command);
    let isolated = isolate_process_group(&mut command, deadline);
    let mut child = command.spawn().map_err(|err| spawn_error(program, &err))?;

    let stdout_handle = child.stdout.take().map(|stdout| {
        forward_stream(
            stdout,
            stream_writer(forward, false),
            program,
            capture_limit,
        )
    });
    let stderr_handle = child
        .stderr
        .take()
        .map(|stderr| forward_stream(stderr, stream_writer(forward, true), program, capture_limit));

    let (id, already_cancelled) = register_child(scope, child, isolated);
    let _registration = Registration { id };
    // Cancellation may have won the race between spawn and registration. The
    // direct child is stopped either way; the group-stop note is carried into
    // the result because a refused group can leave a descendant running even
    // though the leader was reaped.
    if already_cancelled {
        drop(stop(id));
    }

    let status = wait_for_child(program, id, deadline, stop);
    let (stdout, stderr) = join_streams(
        program,
        deadline,
        scope,
        StreamHandles {
            stdout: stdout_handle,
            stderr: stderr_handle,
        },
    );
    // A cancellation sweep during the wait handles the child from the signal
    // path, which has no caller, and stores the group-stop note on the
    // registration. The leader is preserved unreaped until this point so a
    // sweep can still signal its group safely; complete reaps it now and
    // returns the stored note.
    let cancelled_stop_note = complete_registered_child(id);
    compose_run_result(
        program,
        RunResultParts {
            status,
            stdout,
            stderr,
        },
        cancelled_stop_note,
    )
}

/// Returns the writer that forwards one child stream, or discards it in
/// capture-only mode.
fn stream_writer(forward: bool, is_stderr: bool) -> Box<dyn std::io::Write + Send + 'static> {
    if forward {
        Box::new(ProcessStream { is_stderr })
    } else {
        Box::new(std::io::sink())
    }
}

/// The two forwarder handles a streaming child produced.
struct StreamHandles {
    /// Captures and forwards the child's standard output.
    stdout: Option<thread::JoinHandle<Result<CaptureOutcome, SyncError>>>,
    /// Captures and forwards the child's standard error.
    stderr: Option<thread::JoinHandle<Result<CaptureOutcome, SyncError>>>,
}

/// Joins both stream forwarders, keeping each stream's outcome separate.
///
/// Both joins happen even when the child failed: each reports whether output
/// collection had to be detached, and dropping a handle would hide a
/// descendant that still holds the other stream open.
fn join_streams(
    program: &str,
    deadline: Option<Instant>,
    scope: Option<u64>,
    handles: StreamHandles,
) -> (
    Result<CaptureOutcome, SyncError>,
    Result<CaptureOutcome, SyncError>,
) {
    let StreamHandles { stdout, stderr } = handles;
    let joined_stdout = join_forwarder(
        stdout,
        &ForwarderWait {
            program,
            stream_name: "stdout",
            deadline,
            scope,
        },
    );
    let joined_stderr = join_forwarder(
        stderr,
        &ForwarderWait {
            program,
            stream_name: "stderr",
            deadline,
            scope,
        },
    );
    (joined_stdout, joined_stderr)
}

/// Returns an error when `deadline` has already passed.
fn ensure_before_deadline(program: &str, deadline: Option<Instant>) -> Result<(), SyncError> {
    if deadline.is_some_and(|limit| Instant::now() >= limit) {
        return Err(SyncError::DeadlineExceeded {
            program: program.to_owned(),
            stop_note: String::new(),
        });
    }
    Ok(())
}

/// Requests a pidfd bound to the child at spawn on Linux.
///
/// Binding at spawn is what makes the pin race-free: a pidfd opened from a
/// numeric PID after spawn can name a replacement if the original child was
/// reaped and its PID reused first. Standard library spawn requests a pidfd
/// only when it can create one without that race; if none is available, the
/// registration refuses to signal and reports a survivor warning.
#[cfg(target_os = "linux")]
fn request_spawn_pidfd(command: &mut Command) {
    use std::os::linux::process::CommandExt as _;

    command.create_pidfd(true);
}

/// Does nothing where pidfds do not exist; pinning is refused there.
#[cfg(not(target_os = "linux"))]
fn request_spawn_pidfd(_command: &mut Command) {}

/// Moves `command` into its own process group when it must be stoppable.
///
/// A bounded command — and any command cancellation can reach — gets its own
/// process group, so stopping it also stops the descendants it started. A
/// command that inherits a terminal keeps the foreground group: moving it
/// would stop the command on `SIGTTIN` at its first read from standard input.
fn isolate_process_group(command: &mut Command, deadline: Option<Instant>) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        let isolate = deadline.is_some() || should_isolate_group();
        if isolate {
            command.process_group(0);
        }
        isolate
    }
    #[cfg(not(unix))]
    {
        let _ = (command, deadline);
        false
    }
}
