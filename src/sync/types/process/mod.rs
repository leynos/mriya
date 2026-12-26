//! Process-backed command execution and its polling helpers.
//!
//! The stream-forwarding machinery lives in [`forwarding`] and the rules for
//! composing a finished child's status with its captured streams live in
//! [`result`], so this module stays focused on spawning, bounding and stopping
//! the child process.

use std::{
    ffi::OsString,
    process::{Child, Command, ExitStatus, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use super::{command::CommandRunner, destination::CommandOutput};
#[cfg(unix)]
use crate::sync::registry::should_isolate_group;
use crate::sync::{
    SyncError,
    registry::{
        Registration,
        complete_registered_child,
        poll_registered_child,
        register_child,
        terminate_registered_child,
        wait_for_registered_child,
    },
};

mod forwarding;
mod group_stop;
mod result;

#[cfg(test)]
pub(super) use result::collect_output;
pub(super) use result::{RunResultParts, compose_run_result};
#[cfg(test)]
mod process_tests;
#[cfg(all(test, unix))]
mod signal_tests;

#[cfg(test)]
pub(super) use forwarding::wait_for_forwarder;
pub(super) use forwarding::{ForwarderWait, forward_stream, join_forwarder};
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
        run_streaming(program, args, Some(deadline), None)
    }
}

/// How often a deadline-bounded wait checks whether its child has exited.
const DEADLINE_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// The stop operation a streaming run uses at its deadline and when its scope
/// was already cancelled.
type StopCallback<'a> = &'a dyn Fn(u64) -> String;

/// What a streaming run executes.
#[derive(Clone, Copy)]
struct StreamingRequest<'a> {
    /// Program to execute.
    program: &'a str,
    /// Arguments passed to the program.
    args: &'a [OsString],
    /// Optional deadline bounding the run.
    deadline: Option<Instant>,
    /// Operation scope whose cancellation may terminate the child.
    scope: Option<u64>,
}

/// Runs a child, forwarding its streams, and waits for it.
///
/// With a deadline, the child is killed once the deadline passes, so the wait
/// cannot outlive the caller's budget even when the child never exits. The
/// bound is checked before spawning as well, so a phase that has already spent
/// its budget starts no process at all.
pub(super) fn run_streaming(
    program: &str,
    args: &[OsString],
    deadline: Option<Instant>,
    scope: Option<u64>,
) -> Result<CommandOutput, SyncError> {
    let request = StreamingRequest {
        program,
        args,
        deadline,
        scope,
    };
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

    let stdout_handle = child
        .stdout
        .take()
        .map(|stdout| forward_stream(stdout, false, program));
    let stderr_handle = child
        .stderr
        .take()
        .map(|stderr| forward_stream(stderr, true, program));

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

/// The two forwarder handles a streaming child produced.
struct StreamHandles {
    /// Captures and forwards the child's standard output.
    stdout: Option<thread::JoinHandle<Result<String, SyncError>>>,
    /// Captures and forwards the child's standard error.
    stderr: Option<thread::JoinHandle<Result<String, SyncError>>>,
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
) -> (Result<String, SyncError>, Result<String, SyncError>) {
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

/// Runs a captured command, classifying only a start failure as
/// [`SyncError::Spawn`].
///
/// `Command::output()` can fail while reading the child's streams or waiting
/// for it after the child has already started. Only [`Command::spawn`]
/// proves that no process ran, so the wait step is supplied separately and
/// its failure is reported with [`SyncError::Wait`]. The wait parameter is a
/// seam so tests can exercise a post-start failure without relying on an
/// operating-system wait error.
fn run_captured(
    program: &str,
    command: &mut Command,
    wait: impl FnOnce(&str, Child) -> Result<Output, SyncError>,
) -> Result<Output, SyncError> {
    let child = command.spawn().map_err(|err| spawn_error(program, &err))?;
    wait(program, child)
}

/// Waits for a started child and captures its output streams.
fn wait_for_output(program: &str, child: Child) -> Result<Output, SyncError> {
    child
        .wait_with_output()
        .map_err(|err| wait_error(program, &err))
}

/// Waits for the registered child, bounded by `deadline` when present.
fn wait_for_child(
    program: &str,
    id: u64,
    deadline: Option<Instant>,
    stop: StopCallback<'_>,
) -> Result<ExitStatus, SyncError> {
    deadline.map_or_else(
        || {
            wait_for_registered_child(id)
                .map_err(|failure| wait_error_with_note(program, &failure.error, failure.stop_note))
        },
        |limit| wait_bounded(id, limit, program, stop),
    )
}

/// Waits for `child`, killing it once `deadline` passes.
///
/// A completed child is accepted only when the completion is observed before
/// the deadline. An exit observed at or after the deadline is rejected: the
/// budget applies to observing the result as well as to waiting for it, so a
/// caller cannot report success from an attempt that outlived its allowance.
fn wait_bounded(
    id: u64,
    deadline: Instant,
    program: &str,
    stop: StopCallback<'_>,
) -> Result<ExitStatus, SyncError> {
    loop {
        if let Some(status) = poll_registered_child(id)
            .map_err(|failure| wait_error_with_note(program, &failure.error, failure.stop_note))?
        {
            if completed_in_time(Instant::now(), deadline) {
                return Ok(status);
            }
            // The child was observed to exit only after the deadline; leave
            // the group alone and report the exceeded budget.
            return Err(SyncError::DeadlineExceeded {
                program: program.to_owned(),
                stop_note: String::new(),
            });
        }
        let now = Instant::now();
        if now >= deadline {
            // The stopped process group may have refused the signal or lost
            // its kill helper; carry that note with the deadline error.
            let stop_note = stop(id);
            return Err(SyncError::DeadlineExceeded {
                program: program.to_owned(),
                stop_note,
            });
        }
        thread::sleep((deadline - now).min(DEADLINE_POLL_INTERVAL));
    }
}

/// Returns whether a completion observed at `now` is still inside `deadline`.
///
/// Split out so the boundary is specified by a named unit test rather than
/// left implicit in the polling loop.
pub(super) fn completed_in_time(now: Instant, deadline: Instant) -> bool { now < deadline }

/// Builds the error a failed spawn reports.
fn spawn_error(program: &str, err: &std::io::Error) -> SyncError {
    SyncError::Spawn {
        program: program.to_owned(),
        message: err.to_string(),
    }
}

/// Builds the error a failed wait for a started child reports.
fn wait_error(program: &str, err: &std::io::Error) -> SyncError {
    wait_error_with_note(program, err, String::new())
}

/// Builds the error a failed wait reports, keeping the original wait failure
/// and any survivor warning from the registry.
fn wait_error_with_note(program: &str, err: &std::io::Error, stop_note: String) -> SyncError {
    SyncError::Wait {
        program: program.to_owned(),
        message: err.to_string(),
        stop_note,
    }
}
