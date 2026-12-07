//! Streamed command execution with an optional absolute deadline.
//!
//! The forwarders copy child pipes while capturing them, and the deadline
//! runner stops a whole process group once its bound passes. Keeping the
//! machinery apart from the type definitions makes each file read as one
//! concern.

use std::{
    ffi::OsString,
    io::{BufReader, Read, Write},
    thread,
    time::{Duration, Instant},
};

use super::{CommandOutput, CommandRunner, deadline::kill_group};
use crate::sync::SyncError;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

/// Spawns a thread that captures `reader`, forwarding it to this process's
/// stderr (or stdout) as it arrives when `forward` is true.
///
/// The thread returns the captured text, decoded lossily as UTF-8, or a
/// `Spawn` error naming `program` when reading or writing fails. A quiet
/// forwarder captures the same text without writing it anywhere, which is what
/// a parsed probe needs.
pub(super) fn forward_stream(
    reader: impl Read + Send + 'static,
    is_stderr: bool,
    program: &str,
    forward: bool,
) -> thread::JoinHandle<Result<Forwarded, SyncError>> {
    let program_name = program.to_owned();
    thread::spawn(move || {
        let mut buffer = [0_u8; 8192];
        let mut captured = Vec::new();
        let mut buffered_reader = BufReader::new(reader);
        let mut writer: Option<Box<dyn Write>> = forward.then(|| {
            if is_stderr {
                Box::new(std::io::stderr()) as Box<dyn Write>
            } else {
                Box::new(std::io::stdout()) as Box<dyn Write>
            }
        });

        loop {
            let read = buffered_reader
                .read(&mut buffer)
                .map_err(|err| SyncError::Spawn {
                    program: program_name.clone(),
                    message: err.to_string(),
                })?;

            if read == 0 {
                break;
            }

            let (chunk, _) = buffer.split_at(read);
            if let Some(target) = writer.as_mut() {
                target.write_all(chunk).map_err(|err| SyncError::Spawn {
                    program: program_name.clone(),
                    message: err.to_string(),
                })?;
            }
            captured.extend_from_slice(chunk);
        }

        if let Some(target) = writer.as_mut() {
            target.flush().map_err(|err| SyncError::Spawn {
                program: program_name.clone(),
                message: err.to_string(),
            })?;
        }

        let finished_at = Instant::now();
        Ok(Forwarded {
            text: String::from_utf8_lossy(&captured).into_owned(),
            finished_at,
        })
    })
}

/// The text one forwarder captured and when it finished reading.
pub(super) struct Forwarded {
    /// Captured text, decoded lossily as UTF-8.
    pub(super) text: String,
    /// Instant the forwarder's stream reached end of file.
    pub(super) finished_at: Instant,
}

/// Join a forwarder thread, mapping panics and stream errors to
/// [`SyncError::Spawn`].
///
/// Returns an empty string when no forwarder was spawned for the stream. With
/// a deadline, the wait is bounded: a descendant that inherited the output
/// pipe can keep it open after the direct child has exited, and joining
/// without a bound would let that descendant hold the attempt past its
/// lifetime.
pub(super) fn join_forwarder(
    handle: Option<thread::JoinHandle<Result<Forwarded, SyncError>>>,
    wait: &ForwarderWait<'_>,
) -> Result<String, SyncError> {
    let Some(join_handle) = handle else {
        return Ok(String::new());
    };
    let Some(limit) = wait.deadline else {
        return join_unbounded(join_handle, wait).map(|forwarded| forwarded.text);
    };
    join_bounded(join_handle, wait, limit)
}

/// Joins a forwarder that has no deadline.
fn join_unbounded(
    handle: thread::JoinHandle<Result<Forwarded, SyncError>>,
    wait: &ForwarderWait<'_>,
) -> Result<Forwarded, SyncError> {
    handle
        .join()
        .map_err(|_| forwarder_panicked(wait.program, wait.stream_name))?
}

/// Joins a forwarder, refusing a completion that arrived after `limit`.
///
/// The forwarder records when its stream reached end of file. A stream that
/// finished before the deadline is accepted even when this thread only
/// resumes after it, because the pipe was never held open past the bound.
fn join_bounded(
    handle: thread::JoinHandle<Result<Forwarded, SyncError>>,
    wait: &ForwarderWait<'_>,
    limit: Instant,
) -> Result<String, SyncError> {
    loop {
        if handle.is_finished() {
            let forwarded = join_unbounded(handle, wait)?;
            if forwarded.finished_at < limit {
                return Ok(forwarded.text);
            }
            kill_group(wait.group);
            return Err(SyncError::DeadlineExceeded {
                program: wait.program.to_owned(),
                stop_note: String::new(),
            });
        }
        let now = Instant::now();
        if now >= limit {
            return terminate_forwarder(handle, wait);
        }
        thread::sleep((limit - now).min(DEADLINE_POLL_INTERVAL));
    }
}

/// Stops a forwarder that outlived its deadline and reports the overrun.
fn terminate_forwarder(
    handle: thread::JoinHandle<Result<Forwarded, SyncError>>,
    wait: &ForwarderWait<'_>,
) -> Result<String, SyncError> {
    kill_group(wait.group);
    drop(wait_for_forwarder(handle, wait));
    Err(SyncError::DeadlineExceeded {
        program: wait.program.to_owned(),
        stop_note: String::from(
            " (output forwarder did not finish; a descendant may remain alive)",
        ),
    })
}

/// The context a bounded forwarder join needs.
pub(super) struct ForwarderWait<'a> {
    /// Command the forwarder belongs to.
    pub(super) program: &'a str,
    /// Which stream the forwarder reads, for the panic message.
    pub(super) stream_name: &'a str,
    /// Absolute deadline the join must not exceed.
    pub(super) deadline: Option<Instant>,
    /// Process group to stop when the deadline passes.
    pub(super) group: Option<u32>,
}

/// Waits a short, bounded time for a forwarder after its pipes were closed.
///
/// A forwarder whose pipe is still held open is detached rather than joined:
/// the call has already reached its deadline and must return.
pub(super) fn wait_for_forwarder(
    handle: thread::JoinHandle<Result<Forwarded, SyncError>>,
    wait: &ForwarderWait<'_>,
) -> Result<Option<Forwarded>, SyncError> {
    let deadline = Instant::now() + FORWARDER_CLEANUP_GRACE;
    while !handle.is_finished() && Instant::now() < deadline {
        thread::sleep(DEADLINE_POLL_INTERVAL);
    }
    if handle.is_finished() {
        let joined = handle
            .join()
            .map_err(|_| forwarder_panicked(wait.program, wait.stream_name))?;
        return joined.map(Some);
    }
    Ok(None)
}

/// Builds the error a panicked forwarder reports.
pub(super) fn forwarder_panicked(program: &str, stream_name: &str) -> SyncError {
    SyncError::Spawn {
        program: program.to_owned(),
        message: format!("{stream_name} forwarder panicked"),
    }
}

/// How often a deadline-bounded wait checks whether its child has exited.
pub(super) const DEADLINE_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// How long a forwarder is given to finish after its process group is killed.
pub(super) const FORWARDER_CLEANUP_GRACE: Duration = Duration::from_secs(1);

/// Command runner that streams subprocess stdout/stderr while capturing them.
#[derive(Clone, Debug, Default)]
pub struct StreamingCommandRunner;

impl StreamingCommandRunner {
    /// Runs one child under the requested deadline and stream policy.
    fn execute(
        program: &str,
        args: &[OsString],
        deadline: Option<Instant>,
        forward: bool,
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        super::deadline::run_streaming(
            program,
            args,
            super::deadline::StreamOptions {
                deadline,
                forward,
                removed_env: removed,
                isolate_process_group: deadline.is_some(),
            },
        )
    }
}

impl CommandRunner for StreamingCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, None, true, &[])
    }

    /// Runs the command without forwarding either stream.
    ///
    /// The host probe parses its output and must not print it, so this
    /// override keeps the same streaming capture machinery while staying
    /// quiet.
    fn run_captured(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, None, false, &[])
    }

    fn run_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, None, true, removed)
    }

    fn run_captured_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, None, false, removed)
    }

    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, Some(deadline), true, &[])
    }

    fn run_captured_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, Some(deadline), false, &[])
    }
}
