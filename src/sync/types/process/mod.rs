//! Process-backed command execution and its polling helpers.
//!
//! The stream-forwarding machinery lives in [`forwarding`], so this module
//! stays focused on spawning, bounding and stopping the child process.

use std::{
    ffi::OsString,
    io::{self, Write},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use super::{command::CommandRunner, destination::CommandOutput, runner::DEFAULT_CAPTURE_LIMIT};
use crate::sync::SyncError;

mod forwarding;
#[cfg(all(test, unix))]
mod signal_tests;

#[cfg(test)]
pub(super) use forwarding::wait_for_forwarder;
pub(super) use forwarding::{CaptureOutcome, ForwarderWait, forward_stream, join_forwarder};
#[cfg(unix)]
use mriya_process_group::{SignallableGroup, send_group_kill};

/// Real command runner that shells out to the host operating system.
#[derive(Clone, Debug, Default)]
pub struct ProcessCommandRunner;

impl CommandRunner for ProcessCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        let output = Command::new(program)
            .args(args)
            .output()
            .map_err(|err| SyncError::Spawn {
                program: program.to_owned(),
                message: err.to_string(),
            })?;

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
        run_streaming(program, args, Some(deadline), DEFAULT_CAPTURE_LIMIT)
    }
}

/// How often a deadline-bounded wait checks whether its child has exited.
const DEADLINE_POLL_INTERVAL: Duration = Duration::from_millis(5);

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
    capture_limit: usize,
) -> Result<CommandOutput, SyncError> {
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
    // A bounded command gets its own process group, so a timeout can stop the
    // descendants it started rather than only the direct child.
    #[cfg(unix)]
    if deadline.is_some() {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|err| spawn_error(program, &err))?;
    let group = deadline.map(|_| child.id());

    let stdout_handle = child.stdout.take().map(|stdout| {
        forward_stream(
            stdout,
            ProcessStream { is_stderr: false },
            program,
            capture_limit,
        )
    });
    let stderr_handle = child.stderr.take().map(|stderr| {
        forward_stream(
            stderr,
            ProcessStream { is_stderr: true },
            program,
            capture_limit,
        )
    });

    let status = match deadline {
        Some(limit) => wait_bounded(&mut child, limit, program, group),
        None => child.wait().map_err(|err| spawn_error(program, &err)),
    };

    // Join both forwarders even when the child failed: each reports whether
    // output collection had to be detached, and dropping a handle would hide a
    // descendant that still holds the other stream open.
    let stdout = join_forwarder(
        stdout_handle,
        &ForwarderWait {
            program,
            stream_name: "stdout",
            deadline,
        },
    );
    let stderr = join_forwarder(
        stderr_handle,
        &ForwarderWait {
            program,
            stream_name: "stderr",
            deadline,
        },
    );

    match status {
        Err(err) => Err(with_forwarder_cleanup(
            err,
            [forwarder_note(&stdout), forwarder_note(&stderr)],
        )),
        Ok(exit_status) => collect_output(exit_status.code(), stdout, stderr),
    }
}

/// Returns the captured output, or the first forwarder error with the other
/// forwarder's cleanup warning merged in.
///
/// Both joins have already completed when this runs, so an error from one
/// stream must not discard the other stream's warning.
pub(super) fn collect_output(
    code: Option<i32>,
    stdout: Result<CaptureOutcome, SyncError>,
    stderr: Result<CaptureOutcome, SyncError>,
) -> Result<CommandOutput, SyncError> {
    match (stdout, stderr) {
        (Ok(captured_out), Ok(captured_err)) => Ok(CommandOutput {
            code,
            stdout: captured_out.text,
            stderr: captured_err.text,
            stdout_truncated: captured_out.truncated,
            stderr_truncated: captured_err.truncated,
        }),
        (Err(err), other) => Err(with_forwarder_cleanup(err, [None, forwarder_note(&other)])),
        (Ok(_), Err(err)) => Err(with_forwarder_cleanup(err, [None, None])),
    }
}

/// A writer that forwards each chunk to this process's stdout or stderr.
///
/// The stream lock is taken inside `write`, never across a blocking read, so
/// two forwarders can never deadlock by each holding one stream.
struct ProcessStream {
    /// Whether this writer targets stderr rather than stdout.
    is_stderr: bool,
}

impl Write for ProcessStream {
    fn write(&mut self, chunk: &[u8]) -> io::Result<usize> {
        let result = if self.is_stderr {
            let mut stream = io::stderr().lock();
            stream.write_all(chunk).and_then(|()| stream.flush())
        } else {
            let mut stream = io::stdout().lock();
            stream.write_all(chunk).and_then(|()| stream.flush())
        };
        result.map(|()| chunk.len())
    }

    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

/// Appends the forwarders' cleanup warnings to a deadline error.
///
/// The child's own error stays the primary failure; a non-empty note from
/// either forwarder is merged into it, without signalling any process group.
fn with_forwarder_cleanup(mut err: SyncError, notes: [Option<&str>; 2]) -> SyncError {
    if let SyncError::DeadlineExceeded { stop_note, .. } = &mut err {
        for note in notes.into_iter().flatten() {
            if should_merge_note(note, stop_note) {
                stop_note.push_str(note);
            }
        }
    }
    err
}

/// Returns whether `note` adds information the diagnostic does not have yet.
fn should_merge_note(note: &str, stop_note: &str) -> bool {
    !note.is_empty() && !stop_note.contains(note)
}

/// Returns the cleanup note a detached forwarder reported, if any.
fn forwarder_note(result: &Result<CaptureOutcome, SyncError>) -> Option<&str> {
    match result {
        Err(SyncError::DeadlineExceeded { stop_note, .. }) if !stop_note.is_empty() => {
            Some(stop_note)
        }
        _ => None,
    }
}

/// Waits for `child`, killing it once `deadline` passes.
///
/// A completed child is accepted only when the completion is observed before
/// the deadline. An exit observed at or after the deadline is rejected: the
/// budget applies to observing the result as well as to waiting for it, so a
/// caller cannot report success from an attempt that outlived its allowance.
fn wait_bounded(
    child: &mut Child,
    deadline: Instant,
    program: &str,
    group: Option<u32>,
) -> Result<ExitStatus, SyncError> {
    loop {
        if let Some(status) = child.try_wait().map_err(|err| spawn_error(program, &err))? {
            if completed_in_time(Instant::now(), deadline) {
                return Ok(status);
            }
            // The child has been reaped, so its group ID may have been
            // reused; do not signal it.
            return Err(SyncError::DeadlineExceeded {
                program: program.to_owned(),
                stop_note: String::new(),
            });
        }
        let now = Instant::now();
        if now >= deadline {
            let stop_note = kill_tree(child, group);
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

/// Stops a bounded child and every descendant that stayed in its group.
///
/// The caller must invoke this only while `child` is unreaped. A zombie leader
/// keeps its process-group ID from being reused, so signalling the group here
/// cannot reach an unrelated process. Once the leader has been reaped, its
/// group ID may be reassigned and must not be signalled.
///
/// Returns why the group could not be signalled, if it could not. The direct
/// child is killed either way, so the attempt still returns at its deadline.
/// The group signal is sent by `mriya_process_group::send_group_kill`, the
/// only code in the workspace allowed to signal a process; see
/// `tests/process_group_boundary.rs`.
#[cfg(unix)]
fn kill_tree(child: &mut Child, group: Option<u32>) -> String {
    stop_tree(child, group, send_group_kill)
}

/// [`kill_tree`] with the group signaller supplied by the caller.
///
/// Tests drive this with a real child and a recording signaller, so the
/// whole stop sequence, including the refusal note, is checked without
/// ever running `/bin/kill`.
#[cfg(unix)]
fn stop_tree(
    child: &mut Child,
    group: Option<u32>,
    signal: impl FnOnce(SignallableGroup) -> std::io::Result<()>,
) -> String {
    let stop_note = stop_group(group, signal);
    child.kill().ok();
    child.wait().ok();
    stop_note
}

/// Non-Unix builds create no process group, so only the child is stopped.
#[cfg(not(unix))]
fn kill_tree(child: &mut Child, _group: Option<u32>) -> String {
    child.kill().ok();
    child.wait().ok();
    String::new()
}

/// Applies the group-ID guard, then hands an admitted group to `signal`.
///
/// `signal` accepts only a [`SignallableGroup`], which nothing outside the
/// `mriya-process-group` crate can construct without the guard. Tests pass a
/// recording signaller here, so none of them reaches `/bin/kill` with a
/// refused ID.
#[cfg(unix)]
fn stop_group(
    group: Option<u32>,
    signal: impl FnOnce(SignallableGroup) -> std::io::Result<()>,
) -> String {
    let Some(requested) = group else {
        return String::new();
    };
    let Some(admitted) = SignallableGroup::new(requested) else {
        return format!(" (refused to signal process group {requested}: not an ordinary group ID)");
    };
    match signal(admitted) {
        Ok(()) => String::new(),
        Err(err) => format!(" (could not stop the process group: {err})"),
    }
}

/// Builds the error a failed spawn or wait reports.
fn spawn_error(program: &str, err: &std::io::Error) -> SyncError {
    SyncError::Spawn {
        program: program.to_owned(),
        message: err.to_string(),
    }
}
