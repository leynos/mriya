//! Streaming execution and deadline-bounded waiting for child processes.
//!
//! The public runner types build a [`StreamOptions`] value and hand it here;
//! this module owns spawning under a pinned registration, forwarding the
//! child's streams, and bounding the wait by the caller's deadline.

use std::{
    ffi::OsString,
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use super::{
    super::destination::CommandOutput,
    ForwarderWait,
    RunResultParts,
    compose_run_result,
    forward_stream,
    join_forwarder,
    result::merge_stop_note,
    spawn_error,
    wait_error_with_note,
};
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

/// How often a deadline-bounded wait checks whether its child has exited.
pub(crate) const DEADLINE_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// The stop operation a streaming run uses at its deadline and when its scope
/// was already cancelled.
type StopCallback<'a> = &'a dyn Fn(u64) -> String;

/// The bounds, stream policy and environment of one streaming run.
#[derive(Clone, Copy)]
pub(crate) struct StreamOptions<'a> {
    /// Optional deadline bounding the run.
    pub(crate) deadline: Option<Instant>,
    /// Operation scope whose cancellation may terminate the child.
    pub(crate) scope: Option<u64>,
    /// Whether to forward captured bytes to this process's streams.
    pub(crate) forward: bool,
    /// Environment variables removed from the child.
    pub(crate) removed_env: &'a [&'a str],
    /// Whether the child may be placed in its own process group.
    pub(crate) isolate_process_group: bool,
}

/// What a streaming run executes.
#[derive(Clone, Copy)]
pub(crate) struct StreamingRequest<'a> {
    /// Program to execute.
    pub(super) program: &'a str,
    /// Arguments passed to the program.
    pub(super) args: &'a [OsString],
    /// Optional deadline bounding the run.
    pub(super) deadline: Option<Instant>,
    /// Operation scope whose cancellation may terminate the child.
    pub(super) scope: Option<u64>,
    /// Whether to forward captured bytes to this process's streams.
    pub(super) forward: bool,
    /// Environment variables removed from the child.
    pub(super) removed_env: &'a [&'a str],
    /// Whether the child may be placed in its own process group.
    pub(super) isolate_process_group: bool,
}

/// Runs a child, forwarding its streams, and waits for it.
///
/// With a deadline, the child is killed once the deadline passes, so the wait
/// cannot outlive the caller's budget even when the child never exits. The
/// bound is checked before spawning as well, so a phase that has already spent
/// its budget starts no process at all.
pub(crate) fn run_streaming(
    program: &str,
    args: &[OsString],
    options: StreamOptions<'_>,
) -> Result<CommandOutput, SyncError> {
    let request = StreamingRequest {
        program,
        args,
        deadline: options.deadline,
        scope: options.scope,
        forward: options.forward,
        removed_env: options.removed_env,
        isolate_process_group: options.isolate_process_group,
    };
    run_streaming_with_stop(request, &terminate_registered_child)
}

/// [`run_streaming`] with the deadline stop supplied by the caller.
///
/// Tests inject a stop that fails without reaping the leader, so the
/// registration-retention path after the runner returns is exercised
/// deterministically without relying on a real failed signal.
pub(crate) fn run_streaming_with_stop(
    request: StreamingRequest<'_>,
    stop: StopCallback<'_>,
) -> Result<CommandOutput, SyncError> {
    let StreamingRequest {
        program,
        args,
        deadline,
        scope,
        forward,
        removed_env,
        isolate_process_group: allow_isolation,
    } = request;
    ensure_before_deadline(program, deadline)?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in removed_env {
        command.env_remove(name);
    }
    request_spawn_pidfd(&mut command);
    let isolated = isolate_process_group(&mut command, deadline, allow_isolation);
    let mut child = command.spawn().map_err(|err| spawn_error(program, &err))?;

    let stdout_handle = child
        .stdout
        .take()
        .map(|stdout| forward_stream(stdout, false, program, forward));
    let stderr_handle = child
        .stderr
        .take()
        .map(|stderr| forward_stream(stderr, true, program, forward));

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
        &StreamJoin {
            program,
            deadline,
            scope,
            id,
            stop,
        },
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

/// The context needed to join a streaming run's output forwarders.
struct StreamJoin<'a> {
    /// Command name used in errors.
    program: &'a str,
    /// Optional deadline bounding the call.
    deadline: Option<Instant>,
    /// Operation scope whose cancellation may terminate the child.
    scope: Option<u64>,
    /// Registration id of the child that produced the streams.
    id: u64,
    /// Stop operation used when a descendant holds a pipe past the deadline.
    stop: StopCallback<'a>,
}

/// Joins both stream forwarders, keeping each stream's outcome separate.
///
/// A descendant may inherit an output pipe and keep it open after the leader
/// exits. When that happens the leader is still unreaped in the registry, so
/// the pinned registration can safely signal the isolated group at the
/// deadline before the forwarders are detached. Both joins happen even when
/// the child failed: each reports whether output collection had to be
/// detached, and dropping a handle would hide a descendant holding the other
/// stream open.
fn join_streams(
    join: &StreamJoin<'_>,
    handles: StreamHandles,
) -> (Result<String, SyncError>, Result<String, SyncError>) {
    let stop_note = stop_group_if_streams_held(join, &handles);
    let StreamHandles { stdout, stderr } = handles;
    let joined_stdout = join_forwarder(
        stdout,
        &ForwarderWait {
            program: join.program,
            stream_name: "stdout",
            deadline: join.deadline,
            scope: join.scope,
        },
    );
    let joined_stderr = join_forwarder(
        stderr,
        &ForwarderWait {
            program: join.program,
            stream_name: "stderr",
            deadline: join.deadline,
            scope: join.scope,
        },
    );
    (
        merge_deadline_note(joined_stdout, &stop_note),
        merge_deadline_note(joined_stderr, &stop_note),
    )
}

/// Stops the isolated group when output pipes remain open past the deadline.
///
/// Returns the stop note the registration reported, or an empty string when
/// every forwarder finished in time. The leader stays unreaped until after
/// the streams are joined, so the group identifier is reserved and the stop
/// is safe to deliver through the pinned registration.
fn stop_group_if_streams_held(join: &StreamJoin<'_>, handles: &StreamHandles) -> String {
    let Some(limit) = join.deadline else {
        return String::new();
    };
    while !streams_finished(handles) {
        let now = Instant::now();
        if now >= limit {
            return (join.stop)(join.id);
        }
        thread::sleep((limit - now).min(DEADLINE_POLL_INTERVAL));
    }
    String::new()
}

/// Reports whether every spawned forwarder has finished.
fn streams_finished(handles: &StreamHandles) -> bool {
    let stdout_done = handles
        .stdout
        .as_ref()
        .is_none_or(thread::JoinHandle::is_finished);
    let stderr_done = handles
        .stderr
        .as_ref()
        .is_none_or(thread::JoinHandle::is_finished);
    stdout_done && stderr_done
}

/// Merges the deadline-time group-stop note into a forwarder outcome.
fn merge_deadline_note(
    joined: Result<String, SyncError>,
    stop_note: &str,
) -> Result<String, SyncError> {
    joined.map_err(|err| merge_stop_note(err, stop_note))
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
fn isolate_process_group(command: &mut Command, deadline: Option<Instant>, allowed: bool) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        let isolate = allowed && (deadline.is_some() || should_isolate_group());
        if isolate {
            command.process_group(0);
        }
        isolate
    }
    #[cfg(not(unix))]
    {
        let _ = (command, deadline, allowed);
        false
    }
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
pub(crate) fn completed_in_time(now: Instant, deadline: Instant) -> bool { now < deadline }
