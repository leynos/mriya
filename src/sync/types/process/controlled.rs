//! Cancellation-aware process execution for `mriya run`.
//!
//! The controlled path places the child in its own process group so a signal
//! or the outer run budget can stop descendants as well as the direct child.
//! It registers the child through the identity-pinned registry and publishes
//! the active group on the shared [`RunControl`], so the signal supervisor can
//! stop it immediately. Output draining is bounded even when a descendant
//! keeps an inherited pipe open.

use std::{
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::Instant,
};

use super::{
    DEADLINE_POLL_INTERVAL,
    completed_in_time,
    completion_nonce_from_args,
    forwarding::{
        ForwarderWait,
        forward_stream,
        forward_stream_with_completion,
        wait_for_forwarder,
    },
    spawn_error,
};
use crate::{
    run_control::{RunControl, StopReason},
    sync::{
        SyncError,
        registry::{
            Registration,
            complete_registered_child,
            poll_registered_child,
            register_child,
            terminate_registered_child,
        },
    },
};

/// Result of joining one stream forwarder.
struct StreamDrain {
    /// Bytes captured from the stream.
    captured: String,
    /// Cleanup note describing a detached or failed forwarder.
    note: String,
    /// Forwarder failure, when joining reported one.
    error: Option<SyncError>,
}

impl StreamDrain {
    /// Builds an error for a failed or detached forwarder, if either occurred.
    fn failure(&self, program: &str) -> Option<SyncError> {
        if let Some(error) = &self.error {
            return Some(error.clone());
        }
        if self.note.is_empty() {
            return None;
        }
        Some(SyncError::Forwarding {
            program: program.to_owned(),
            message: self.note.trim().to_owned(),
            captured: self.captured.clone(),
        })
    }
}

/// Runs `command` under the shared run control.
///
/// A stop recorded on `control` or the earlier of `command.deadline` and the
/// control's deadline stops the whole child process group. A stop recorded on
/// `control` is reported as [`SyncError::Cancelled`], while an expired per-call
/// deadline is reported as [`SyncError::DeadlineExceeded`].
pub(in crate::sync) fn run_streaming_controlled(
    command: &super::super::ControlledCommand<'_>,
    scope: Option<u64>,
    control: &RunControl,
) -> Result<super::super::CommandOutput, SyncError> {
    let program = command.program;
    if let Some(reason) = control.poll_stop() {
        return Err(cancelled_error(program, reason, String::new()));
    }
    if command
        .deadline
        .is_some_and(|limit| Instant::now() >= limit)
    {
        return Err(SyncError::DeadlineExceeded {
            program: program.to_owned(),
            stop_note: String::new(),
        });
    }

    let ControlledChild {
        child,
        group,
        stdout_handle,
        stderr_handle,
    } = spawn_controlled_child(command)?;
    let (id, already_cancelled) = register_child(scope, child, true);
    let _registration = Registration { id };
    control.register_active_group(group);

    if already_cancelled {
        let _note = terminate_registered_child(id);
    }

    let status = wait_controlled(id, program, command.deadline, control);
    // Whether the leader exited on its own or was stopped, any descendants it
    // started remain in the group and may hold the output pipes. Stopping the
    // group now keeps the drain bounded and prevents a background child from
    // outliving the command. The leader has not been reaped yet, so its pinned
    // identity still reserves the group.
    let stop_note = terminate_registered_child(id);
    control.clear_active_group(group);

    let stdout = drain_forwarder(stdout_handle, program, "stdout");
    let stderr = drain_forwarder(stderr_handle, program, "stderr");

    let stored_note = combine_stop_notes(stop_note, complete_registered_child(id));
    let notes = [
        non_empty(&stdout.note),
        non_empty(&stderr.note),
        non_empty(&stored_note),
    ];
    match status {
        Err(err) => Err(merge_notes(err, notes)),
        Ok(exit_status) => {
            if let Some(reason) = control.poll_stop() {
                return Err(merge_notes(
                    cancelled_error(program, reason, String::new()),
                    notes,
                ));
            }
            if !stored_note.is_empty() {
                // A group stop that could not be confirmed may leave a
                // descendant alive. Report that as a wait cleanup failure
                // rather than a cancellation, keeping any captured output.
                return Err(SyncError::Wait {
                    program: program.to_owned(),
                    message: format!(
                        "the command exited but its process group could not be confirmed stopped{stored_note}"
                    ),
                    stop_note: stored_note,
                });
            }
            if let Some(error) = stdout.failure(program).or_else(|| stderr.failure(program)) {
                return Err(error);
            }
            super::collect_output(exit_status.code(), Ok(stdout.captured), Ok(stderr.captured))
        }
    }
}

/// A spawned child, its group identifier, and its stream forwarders.
struct ControlledChild {
    /// Spawned child process.
    child: Child,
    /// Process group identifier on Unix, zero elsewhere.
    group: u32,
    /// Forwarder for standard output.
    stdout_handle: Option<thread::JoinHandle<Result<String, SyncError>>>,
    /// Forwarder for standard error.
    stderr_handle: Option<thread::JoinHandle<Result<String, SyncError>>>,
}

/// Spawns a child in its own process group and starts forwarding its streams.
fn spawn_controlled_child(
    command: &super::super::ControlledCommand<'_>,
) -> Result<ControlledChild, SyncError> {
    let program = command.program;
    let mut spawned = Command::new(program);
    spawned
        .args(command.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    super::request_spawn_pidfd(&mut spawned);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        spawned.process_group(0);
    }

    let mut child = spawned.spawn().map_err(|err| spawn_error(program, &err))?;
    let group = process_group_id(&child);
    let completion_nonce = completion_nonce_from_args(command.args);
    let stdout_handle = child
        .stdout
        .take()
        .map(|stdout| forward_stream(stdout, false, program));
    let stderr_handle = child
        .stderr
        .take()
        .map(|stderr| forward_stream_with_completion(stderr, true, program, completion_nonce));

    Ok(ControlledChild {
        child,
        group,
        stdout_handle,
        stderr_handle,
    })
}

/// Returns the child's process-group identifier on Unix, or zero elsewhere.
#[cfg(unix)]
fn process_group_id(child: &Child) -> u32 { child.id() }

/// Returns zero on platforms with no process-group signalling.
#[cfg(not(unix))]
const fn process_group_id(_child: &Child) -> u32 { 0 }

/// Combines two stop notes without duplicating the earlier one.
fn combine_stop_notes(first: String, second: String) -> String {
    if second.is_empty() || first.contains(&second) {
        return first;
    }
    if first.is_empty() {
        return second;
    }
    format!("{first} {second}")
}

/// Returns the note when it is non-empty.
fn non_empty(note: &str) -> Option<&str> { (!note.is_empty()).then_some(note) }

/// Waits for the registered child, stopping its group on a stop or deadline.
fn wait_controlled(
    id: u64,
    program: &str,
    deadline: Option<Instant>,
    control: &RunControl,
) -> Result<ExitStatus, SyncError> {
    loop {
        if let Some(reason) = control.poll_stop() {
            return Err(cancelled_error(
                program,
                reason,
                terminate_registered_child(id),
            ));
        }
        if let Some(outcome) = poll_wait_outcome(id, program, deadline)? {
            return Ok(outcome);
        }
        let now = Instant::now();
        if let Some(stop_note) = deadline_stop(id, deadline, now) {
            return Err(SyncError::DeadlineExceeded {
                program: program.to_owned(),
                stop_note,
            });
        }
        thread::sleep(wait_pause(deadline, now));
    }
}

/// Polls one registered child, distinguishing a completed exit from a deadline.
fn poll_wait_outcome(
    id: u64,
    program: &str,
    deadline: Option<Instant>,
) -> Result<Option<ExitStatus>, SyncError> {
    match poll_registered_child(id) {
        Ok(Some(status)) => {
            if deadline.is_none_or(|limit| completed_in_time(Instant::now(), limit)) {
                Ok(Some(status))
            } else {
                Err(SyncError::DeadlineExceeded {
                    program: program.to_owned(),
                    stop_note: String::new(),
                })
            }
        }
        Ok(None) => Ok(None),
        Err(failure) => Err(SyncError::Wait {
            program: program.to_owned(),
            message: failure.error.to_string(),
            stop_note: failure.stop_note,
        }),
    }
}

/// Stops the child group and returns the cleanup note when `now` passed the
/// per-call deadline.
fn deadline_stop(id: u64, deadline: Option<Instant>, now: Instant) -> Option<String> {
    let limit = deadline?;
    (now >= limit).then(|| terminate_registered_child(id))
}

/// Returns how long to wait before polling the child again.
fn wait_pause(deadline: Option<Instant>, now: Instant) -> std::time::Duration {
    deadline
        .and_then(|limit| limit.checked_duration_since(now))
        .map_or(DEADLINE_POLL_INTERVAL, |remaining| {
            remaining.min(DEADLINE_POLL_INTERVAL)
        })
}

/// Joins one forwarder with the shared bounded cleanup grace.
///
/// A forwarder that reported a stream error keeps the output it captured
/// before the error, and a detached forwarder keeps its survivor note, so a
/// successful exit status is never verified with silently incomplete output.
fn drain_forwarder(
    handle: Option<thread::JoinHandle<Result<String, SyncError>>>,
    program: &str,
    stream_name: &str,
) -> StreamDrain {
    let Some(join_handle) = handle else {
        return StreamDrain {
            captured: String::new(),
            note: String::new(),
            error: None,
        };
    };
    match wait_for_forwarder(
        join_handle,
        &ForwarderWait {
            program,
            stream_name,
            deadline: None,
            scope: None,
        },
    ) {
        Ok((captured, note)) => StreamDrain {
            captured,
            note,
            error: None,
        },
        Err(error) => StreamDrain {
            captured: error.captured().to_owned(),
            note: format!(" ({error})"),
            error: Some(error),
        },
    }
}

/// Builds a cancellation error for `reason`.
fn cancelled_error(program: &str, reason: StopReason, stop_note: String) -> SyncError {
    SyncError::Cancelled {
        program: program.to_owned(),
        reason,
        stop_note,
    }
}

/// Merges forwarder cleanup notes into a cancellation or deadline error.
fn merge_notes(mut err: SyncError, notes: [Option<&str>; 3]) -> SyncError {
    match &mut err {
        SyncError::Cancelled { stop_note, .. } | SyncError::DeadlineExceeded { stop_note, .. } => {
            for note in notes.into_iter().flatten() {
                if !stop_note.contains(note) {
                    stop_note.push_str(note);
                }
            }
        }
        _ => {}
    }
    err
}
