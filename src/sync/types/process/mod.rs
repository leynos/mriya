//! Process-backed command execution and its polling helpers.
//!
//! The stream-forwarding machinery lives in [`forwarding`] and the rules for
//! composing a finished child's status with its captured streams live in
//! [`result`], so this module stays focused on spawning, bounding and stopping
//! the child process.

use std::{
    ffi::OsString,
    process::{Child, Command, ExitStatus, Stdio},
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
        poll_registered_child,
        register_child,
        terminate_registered_child,
        wait_for_registered_child,
    },
};

mod forwarding;
mod result;

#[cfg(test)]
pub(super) use result::collect_output;
pub(super) use result::{RunResultParts, compose_run_result};
#[cfg(all(test, unix))]
mod signal_tests;

#[cfg(test)]
pub(super) use forwarding::wait_for_forwarder;
pub(super) use forwarding::{ForwarderWait, forward_stream, join_forwarder};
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
    ensure_before_deadline(program, deadline)?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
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
        drop(terminate_registered_child(id));
    }

    let status = wait_for_child(program, id, deadline);
    let (stdout, stderr) = join_streams(
        program,
        deadline,
        scope,
        StreamHandles {
            stdout: stdout_handle,
            stderr: stderr_handle,
        },
    );
    // A cancellation sweep during the wait reaps the child from the signal
    // path, which has no caller, and stores the group-stop note on the
    // registration. Read it here so that note reaches the result too: a
    // surviving descendant must not vanish because a successful drain left no
    // replacement warning.
    let cancelled_stop_note = terminate_registered_child(id);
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

/// Waits for the registered child, bounded by `deadline` when present.
fn wait_for_child(
    program: &str,
    id: u64,
    deadline: Option<Instant>,
) -> Result<ExitStatus, SyncError> {
    deadline.map_or_else(
        || wait_for_registered_child(id).map_err(|err| spawn_error(program, &err)),
        |limit| wait_bounded(id, limit, program),
    )
}

/// Waits for `child`, killing it once `deadline` passes.
///
/// A completed child is accepted only when the completion is observed before
/// the deadline. An exit observed at or after the deadline is rejected: the
/// budget applies to observing the result as well as to waiting for it, so a
/// caller cannot report success from an attempt that outlived its allowance.
fn wait_bounded(id: u64, deadline: Instant, program: &str) -> Result<ExitStatus, SyncError> {
    loop {
        if let Some(status) = poll_registered_child(id).map_err(|err| spawn_error(program, &err))? {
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
            // The stopped process group may have refused the signal or lost
            // its kill helper; carry that note with the deadline error.
            let stop_note = terminate_registered_child(id);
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
pub(in crate::sync) fn kill_tree(child: &mut Child, group: Option<u32>) -> String {
    stop_tree(child, group, send_group_kill)
}

/// [`kill_tree`] with the group signaller supplied by the caller.
///
/// Tests drive this with a real child and a recording signaller, so the
/// whole stop sequence, including the refusal note, is checked without
/// ever running `/bin/kill`.
#[cfg(unix)]
pub(in crate::sync) fn stop_tree(
    child: &mut Child,
    group: Option<u32>,
    signal: impl FnOnce(SignallableGroup) -> std::io::Result<()>,
) -> String {
    let stop_note = stop_group(group, signal);
    child.kill().ok();
    child.wait().ok();
    stop_note
}

/// Stops a surviving process group whose leader has already been reaped.
///
/// A launcher that exits can leave a descendant holding the output pipes in the
/// launcher's group. The leader is reaped, so the group ID is free to be reused,
/// and it may only be signalled while `belongs_to_run` proves it is still this
/// run's. When the proof holds, the group is signalled through the same guarded
/// path as [`kill_tree`], without an unreaped child to kill.
///
/// # Returns
///
/// An empty string when there is nothing to do or the group was signalled. A
/// non-empty note names a group that was proven reused, found empty, or could
/// not be proven, so the caller reports that a descendant may remain alive
/// rather than claiming a clean stop.
///
/// [`kill_tree`]: self::kill_tree
#[cfg(unix)]
pub(in crate::sync) fn kill_group_of_reaped_leader(
    group: Option<u32>,
    belongs_to_run: impl FnOnce(u32) -> bool,
) -> String {
    stop_surviving_group(group, belongs_to_run, send_group_kill)
}

/// [`kill_group_of_reaped_leader`] with an injectable signaller.
///
/// Tests pass a recording signaller and a scripted `belongs_to_run`, so the
/// proof and the refusal note are checked without running `/bin/kill` or
/// signalling a group that may not be the run's.
#[cfg(unix)]
pub(in crate::sync) fn stop_surviving_group(
    group: Option<u32>,
    belongs_to_run: impl FnOnce(u32) -> bool,
    signal: impl FnOnce(SignallableGroup) -> std::io::Result<()>,
) -> String {
    let Some(requested) = group else {
        return String::new();
    };
    if !belongs_to_run(requested) {
        return String::from(
            " (the reaped leader's process group may have been reused, so a descendant may \
             remain alive)",
        );
    }
    stop_group(Some(requested), signal)
}

/// Non-Unix builds create no process group, so only the child is stopped.
#[cfg(not(unix))]
pub(in crate::sync) fn kill_tree(child: &mut Child, _group: Option<u32>) -> String {
    child.kill().ok();
    child.wait().ok();
    String::new()
}

/// Non-Unix builds have no process group to stop once the leader is reaped.
#[cfg(not(unix))]
pub(in crate::sync) fn kill_group_of_reaped_leader(_group: Option<u32>) -> String { String::new() }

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
