//! Bounded waiting for one child process and its output streams.
//!
//! A waiter thread owns the child, so the completion time is recorded
//! independently of the caller's polling. On Unix the waiter observes the
//! leader's exit without reaping it, which keeps the leader's process-group ID
//! reserved until the output pipes close or the caller asks for the group to
//! be stopped. Only the waiter thread may signal the group, because only it
//! knows the child is still unreaped and the group ID cannot belong to an
//! unrelated group.

use std::{
    io,
    process::ExitStatus,
    sync::{Arc, mpsc::Receiver},
    thread,
    time::{Duration, Instant},
};

use mriya_process_group::SignallableGroup;

pub(super) use super::waiter_state::{
    CompletionSlot,
    ExitSignal,
    ExitWait,
    StopRequest,
    WaiterReport,
    wait_for_exit,
};
use super::{
    streaming::{
        DEADLINE_POLL_INTERVAL,
        FORWARDER_CLEANUP_GRACE,
        Forwarded,
        collect_output,
        forwarder_note,
        join_streams,
        with_forwarder_cleanup,
    },
    waiter_thread::spawn_waiter,
};
use crate::sync::{CommandOutput, SyncError};

/// How long the caller waits for the waiter to report a reaped child.
const REAP_CONFIRMATION_GRACE: Duration = Duration::from_secs(5);

/// How long the caller waits for the waiter to confirm a stop request.
///
/// The bound keeps a child stuck in uninterruptible I/O from holding the call
/// open: the waiter keeps trying to reap it after the caller has returned.
pub(super) const STOP_CONFIRMATION_GRACE: Duration = Duration::from_millis(100);

/// The cleanup note reported when no stop confirmation arrived in time.
///
/// The waiter may not have observed the request yet, so the diagnostic must
/// not present the stop as done; it says the stop was requested and that the
/// waiter is still working on it.
pub(super) const UNCONFIRMED_STOP_NOTE: &str =
    " (the stop was requested but not confirmed; the command waiter keeps trying)";

/// One bounded child and the deadline and streams it must honour.
pub(super) struct BoundedCommand<'a> {
    /// Absolute time by which the whole call must finish.
    pub(super) limit: Instant,
    /// Command name used in errors.
    pub(super) program: &'a str,
    /// Admitted process group for the child, when one exists.
    pub(super) group: Option<SignallableGroup>,
    /// Stdout forwarder, when the stream was piped.
    pub(super) stdout: Option<thread::JoinHandle<Result<Forwarded, SyncError>>>,
    /// Stderr forwarder, when the stream was piped.
    pub(super) stderr: Option<thread::JoinHandle<Result<Forwarded, SyncError>>>,
}

/// Runs `child` to completion, joining its output streams without outliving
/// the command's deadline.
///
/// The leader's exit is observed without reaping on Unix, so the waiter can
/// still stop the isolated group if a descendant holds an output pipe past the
/// deadline. Once both pipes close in time, the waiter reaps the child and the
/// captured output is returned.
pub(super) fn wait_bounded(
    child: std::process::Child,
    command: BoundedCommand<'_>,
) -> Result<CommandOutput, SyncError> {
    let BoundedCommand {
        limit,
        program,
        group,
        stdout,
        stderr,
    } = command;
    let stop = Arc::new(StopRequest::default());
    let reap = Arc::new(StopRequest::default());
    let (exit_receiver, report_receiver, completion) =
        spawn_waiter(child, group, Arc::clone(&stop), Arc::clone(&reap));
    let control = WaiterControl {
        stop: &stop,
        reap: &reap,
        report: &report_receiver,
    };

    let exited_at = match wait_for_exit(&exit_receiver, &completion, limit) {
        ExitWait::Exited(at) => at,
        ExitWait::DeadlineReached => {
            return expire(&control, program, Pipes { stdout, stderr });
        }
        ExitWait::Failed(err) => {
            let (joined_out, joined_err) = join_streams(program, Some(limit), stdout, stderr);
            return Err(with_forwarder_cleanup(
                spawn_error(program, &err),
                [forwarder_note(&joined_out), forwarder_note(&joined_err)],
            ));
        }
    };

    wait_for_pipes(
        &control,
        PendingChild {
            program,
            limit,
            exited_at,
        },
        Pipes { stdout, stderr },
    )
}

/// The waiter's stop, reap, and report channels.
struct WaiterControl<'a> {
    /// Request to stop the group and reap the child.
    stop: &'a StopRequest,
    /// Request to reap a child whose exit was observed unreaped.
    reap: &'a StopRequest,
    /// Report sent by the waiter once the child has been reaped.
    report: &'a Receiver<WaiterReport>,
}

/// A bounded call's output forwarders.
struct Pipes {
    /// Stdout forwarder, when the stream was piped.
    stdout: Option<thread::JoinHandle<Result<Forwarded, SyncError>>>,
    /// Stderr forwarder, when the stream was piped.
    stderr: Option<thread::JoinHandle<Result<Forwarded, SyncError>>>,
}

/// The joined outcome of both output streams.
struct Finished {
    /// Stdout capture or failure.
    stdout: Result<String, SyncError>,
    /// Stderr capture or failure.
    stderr: Result<String, SyncError>,
}

/// The bound and observed facts one pipe wait needs.
#[derive(Clone, Copy)]
struct PendingChild<'a> {
    /// Command name used in errors.
    program: &'a str,
    /// Absolute time by which the whole call must finish.
    limit: Instant,
    /// Instant the waiter observed the leader exit.
    exited_at: Instant,
}

/// Waits until both pipes close before the limit, or stops the group.
fn wait_for_pipes(
    control: &WaiterControl<'_>,
    pending: PendingChild<'_>,
    pipes: Pipes,
) -> Result<CommandOutput, SyncError> {
    let Pipes { stdout, stderr } = pipes;
    if !wait_until_pipes_close(stdout.as_ref(), stderr.as_ref(), pending.limit) {
        return expire(control, pending.program, Pipes { stdout, stderr });
    }
    let (stdout_result, stderr_result) =
        settle_finished(pending.program, pending.limit, stdout, stderr);
    let overran = matches!(stdout_result, Err(SyncError::DeadlineExceeded { .. }))
        || matches!(stderr_result, Err(SyncError::DeadlineExceeded { .. }));
    if overran {
        let finished = Finished {
            stdout: stdout_result,
            stderr: stderr_result,
        };
        return expire_after_overrun(control, pending, &finished);
    }
    let status = reap_child(control.reap, control.report, pending.program)?;
    if pending.exited_at >= pending.limit {
        return Err(SyncError::DeadlineExceeded {
            program: pending.program.to_owned(),
            stop_note: String::new(),
        });
    }
    collect_output(status.code(), stdout_result, stderr_result)
}

/// Waits, bounded by `limit`, until both forwarder threads have finished.
fn wait_until_pipes_close(
    stdout: Option<&thread::JoinHandle<Result<Forwarded, SyncError>>>,
    stderr: Option<&thread::JoinHandle<Result<Forwarded, SyncError>>>,
    limit: Instant,
) -> bool {
    loop {
        if is_finished(stdout) && is_finished(stderr) {
            return true;
        }
        let now = Instant::now();
        if now >= limit {
            return false;
        }
        thread::sleep((limit - now).min(DEADLINE_POLL_INTERVAL));
    }
}

/// Reports whether a forwarder handle has finished, or none exists.
fn is_finished(handle: Option<&thread::JoinHandle<Result<Forwarded, SyncError>>>) -> bool {
    handle.is_none_or(thread::JoinHandle::is_finished)
}

/// Joins forwarders that have already finished and turns late ones into
/// deadline errors.
fn settle_finished(
    program: &str,
    limit: Instant,
    stdout: Option<thread::JoinHandle<Result<Forwarded, SyncError>>>,
    stderr: Option<thread::JoinHandle<Result<Forwarded, SyncError>>>,
) -> (Result<String, SyncError>, Result<String, SyncError>) {
    let finish = |handle: Option<thread::JoinHandle<Result<Forwarded, SyncError>>>,
                  stream_name: &str| {
        let Some(join_handle) = handle else {
            return Ok(String::new());
        };
        let joined = join_handle.join().map_err(|_| SyncError::Spawn {
            program: program.to_owned(),
            message: format!("{stream_name} forwarder panicked"),
        })?;
        let forwarded = joined?;
        if forwarded.finished_at < limit {
            Ok(forwarded.text)
        } else {
            Err(SyncError::DeadlineExceeded {
                program: program.to_owned(),
                stop_note: String::new(),
            })
        }
    };
    (finish(stdout, "stdout"), finish(stderr, "stderr"))
}

/// Stops the group after the pipes overran, then reports the expiry.
fn expire_after_overrun(
    control: &WaiterControl<'_>,
    pending: PendingChild<'_>,
    finished: &Finished,
) -> Result<CommandOutput, SyncError> {
    let stop_note = request_stop(control.stop, control.report);
    let err = SyncError::DeadlineExceeded {
        program: pending.program.to_owned(),
        stop_note,
    };
    Err(with_forwarder_cleanup(
        err,
        [
            forwarder_note(&finished.stdout),
            forwarder_note(&finished.stderr),
        ],
    ))
}

/// Asks the waiter to stop and reap, then joins streams bounded by the grace.
fn expire(
    control: &WaiterControl<'_>,
    program: &str,
    pipes: Pipes,
) -> Result<CommandOutput, SyncError> {
    let stop_note = request_stop(control.stop, control.report);
    let join_limit = Instant::now() + FORWARDER_CLEANUP_GRACE;
    let (joined_out, joined_err) =
        join_streams(program, Some(join_limit), pipes.stdout, pipes.stderr);
    Err(with_forwarder_cleanup(
        SyncError::DeadlineExceeded {
            program: program.to_owned(),
            stop_note,
        },
        [forwarder_note(&joined_out), forwarder_note(&joined_err)],
    ))
}

/// Requests a stop and returns the cleanup note the waiter reported.
fn request_stop(stop: &StopRequest, report_receiver: &Receiver<WaiterReport>) -> String {
    stop.request();
    match report_receiver.recv_timeout(STOP_CONFIRMATION_GRACE) {
        Ok(report) => report.stop_note.unwrap_or_default(),
        Err(_) => String::from(UNCONFIRMED_STOP_NOTE),
    }
}

/// Requests a reap after the pipes closed in time and returns the status.
fn reap_child(
    reap: &StopRequest,
    report_receiver: &Receiver<WaiterReport>,
    program: &str,
) -> Result<ExitStatus, SyncError> {
    reap.request();
    let report = report_receiver
        .recv_timeout(REAP_CONFIRMATION_GRACE)
        .map_err(|_| {
            spawn_error(
                program,
                &io::Error::other("the command waiter did not report the reaped child"),
            )
        })?;
    report.outcome.map_err(|err| spawn_error(program, &err))
}

/// Builds the error a failed spawn or wait reports.
fn spawn_error(program: &str, err: &io::Error) -> SyncError {
    SyncError::Spawn {
        program: program.to_owned(),
        message: err.to_string(),
    }
}

#[cfg(test)]
pub(super) use super::waiter_thread::stop_child_with;

#[cfg(test)]
#[path = "waiter_tests.rs"]
mod tests;
