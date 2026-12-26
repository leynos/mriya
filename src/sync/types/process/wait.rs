//! Child-process waiting, deadline polling and process-stream forwarding.
//!
//! Keeping the waiting and error-classification helpers apart from the
//! streaming runner leaves the spawn and registration sequence reviewable on
//! its own.

use std::{
    io::{self, Write},
    process::{Child, Command, ExitStatus, Output},
    thread,
    time::{Duration, Instant},
};

use crate::sync::{
    SyncError,
    registry::{poll_registered_child, wait_for_registered_child},
};

/// How often a deadline-bounded wait checks whether its child has exited.
pub(in crate::sync::types) const DEADLINE_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// The stop operation a streaming run uses at its deadline and when its scope
/// was already cancelled.
pub(super) type StopCallback<'a> = &'a dyn Fn(u64) -> String;

/// Runs a captured command, classifying only a start failure as
/// [`SyncError::Spawn`].
///
/// `Command::output()` can fail while reading the child's streams or waiting
/// for it after the child has already started. Only [`Command::spawn`]
/// proves that no process ran, so the wait step is supplied separately and
/// its failure is reported with [`SyncError::Wait`]. The wait parameter is a
/// seam so tests can exercise a post-start failure without relying on an
/// operating-system wait error.
pub(super) fn run_captured(
    program: &str,
    command: &mut Command,
    wait: impl FnOnce(&str, Child) -> Result<Output, SyncError>,
) -> Result<Output, SyncError> {
    let child = command.spawn().map_err(|err| spawn_error(program, &err))?;
    wait(program, child)
}

/// Waits for a started child and captures its output streams.
pub(super) fn wait_for_output(program: &str, child: Child) -> Result<Output, SyncError> {
    child
        .wait_with_output()
        .map_err(|err| wait_error(program, &err))
}

/// Waits for the registered child, bounded by `deadline` when present.
pub(super) fn wait_for_child(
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

/// A writer that forwards each chunk to this process's stdout or stderr.
///
/// The stream lock is taken inside `write`, never across a blocking read, so
/// two forwarders can never deadlock by each holding one stream.
pub(super) struct ProcessStream {
    /// Whether this writer targets stderr rather than stdout.
    pub(super) is_stderr: bool,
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
pub(in crate::sync::types) fn completed_in_time(now: Instant, deadline: Instant) -> bool {
    now < deadline
}

/// Builds the error a failed spawn reports.
pub(super) fn spawn_error(program: &str, err: &std::io::Error) -> SyncError {
    SyncError::Spawn {
        program: program.to_owned(),
        message: err.to_string(),
    }
}

/// Builds the error a failed wait for a started child reports.
pub(super) fn wait_error(program: &str, err: &std::io::Error) -> SyncError {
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
