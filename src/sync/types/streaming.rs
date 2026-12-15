//! Streamed command execution with an optional absolute deadline.
//!
//! The forwarders copy child pipes while capturing them, and their join is
//! bounded so a descendant that inherited a pipe cannot hold an attempt past
//! its lifetime. Keeping the machinery apart from the type definitions makes
//! each file read as one concern.

use std::{
    ffi::OsString,
    io::{BufReader, Read, Write},
    thread,
    time::{Duration, Instant},
};

use super::{CommandOutput, CommandRunner};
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
            // The child has already been reaped, so its process-group ID may
            // have been reused; this must not signal the group.
            return Err(SyncError::DeadlineExceeded {
                program: wait.program.to_owned(),
                stop_note: String::new(),
            });
        }
        let now = Instant::now();
        if now >= limit {
            return detach_forwarder(handle, wait, limit);
        }
        thread::sleep((limit - now).min(DEADLINE_POLL_INTERVAL));
    }
}

/// Detaches a forwarder that outlived its deadline and reports the overrun.
///
/// The child has already been reaped by the bounded wait, so the group is
/// never signalled here. A forwarder that finished before `limit` is still
/// accepted, matching the bounded join: the pipe was not held open past the
/// bound even though this thread only observed the completion during the
/// cleanup grace. A forwarder that finishes inside that grace after the
/// deadline leaves no survivor note; one that is still running is detached,
/// and the note reports that a descendant may hold the pipe.
fn detach_forwarder(
    handle: thread::JoinHandle<Result<Forwarded, SyncError>>,
    wait: &ForwarderWait<'_>,
    limit: Instant,
) -> Result<String, SyncError> {
    let stop_note = match wait_for_forwarder(handle, wait)? {
        Some(forwarded) if forwarded.finished_at < limit => return Ok(forwarded.text),
        Some(_) => String::new(),
        None => String::from(" (output forwarder did not finish; a descendant may remain alive)"),
    };
    Err(SyncError::DeadlineExceeded {
        program: wait.program.to_owned(),
        stop_note,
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
}

/// Joins both stream forwarders, retaining each outcome for note merging.
///
/// Both handles are always joined: an error from one stream must not drop the
/// other handle before its cleanup note has been observed.
pub(super) fn join_streams(
    program: &str,
    deadline: Option<Instant>,
    stdout: Option<thread::JoinHandle<Result<Forwarded, SyncError>>>,
    stderr: Option<thread::JoinHandle<Result<Forwarded, SyncError>>>,
) -> (Result<String, SyncError>, Result<String, SyncError>) {
    let wait = |stream_name| ForwarderWait {
        program,
        stream_name,
        deadline,
    };
    (
        join_forwarder(stdout, &wait("stdout")),
        join_forwarder(stderr, &wait("stderr")),
    )
}

/// Returns the captured output, or the first forwarder error with the other
/// forwarder's cleanup warning merged in.
///
/// Both joins have already completed when this runs, so an error from one
/// stream must not discard the other stream's warning.
pub(super) fn collect_output(
    code: Option<i32>,
    stdout: Result<String, SyncError>,
    stderr: Result<String, SyncError>,
) -> Result<CommandOutput, SyncError> {
    match (stdout, stderr) {
        (Ok(captured_out), Ok(captured_err)) => Ok(CommandOutput {
            code,
            stdout: captured_out,
            stderr: captured_err,
        }),
        (Err(err), other) => Err(with_forwarder_cleanup(err, [None, forwarder_note(&other)])),
        (Ok(_), Err(err)) => Err(with_forwarder_cleanup(err, [None, None])),
    }
}

/// Appends the forwarders' cleanup warnings to a deadline error.
///
/// The child's own error stays the primary failure; a non-empty note from
/// either forwarder is merged into it, without signalling any process group.
pub(super) fn with_forwarder_cleanup(mut err: SyncError, notes: [Option<&str>; 2]) -> SyncError {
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

/// Returns the cleanup note a forwarded stream reported, if any.
pub(super) fn forwarder_note(result: &Result<String, SyncError>) -> Option<&str> {
    match result {
        Err(SyncError::DeadlineExceeded { stop_note, .. }) if !stop_note.is_empty() => {
            Some(stop_note)
        }
        _ => None,
    }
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
///
/// A bounded child is isolated into its own process group by default, so the
/// deadline can stop every descendant. Isolation takes the child out of the
/// terminal's foreground group, though, so an interactive SSH session that
/// reads `/dev/tty` is stopped with `SIGTTIN`. A caller that allows
/// interactive authentication disables isolation and keeps only the
/// direct-child bound.
#[derive(Clone, Debug)]
pub struct StreamingCommandRunner {
    /// Whether a bounded child is placed in its own process group.
    isolate_process_group: bool,
}

impl Default for StreamingCommandRunner {
    fn default() -> Self {
        Self {
            isolate_process_group: true,
        }
    }
}

impl StreamingCommandRunner {
    /// Returns a runner that keeps bounded children in the foreground group.
    ///
    /// Use this for a caller that may need to authenticate interactively, such
    /// as an `mriya init` probe while `ssh_batch_mode` is off.
    #[must_use]
    pub const fn without_process_group_isolation() -> Self {
        Self {
            isolate_process_group: false,
        }
    }

    /// Runs one child under the supplied stream options.
    fn execute(
        program: &str,
        args: &[OsString],
        options: super::deadline::StreamOptions<'_>,
    ) -> Result<CommandOutput, SyncError> {
        super::deadline::run_streaming(program, args, options)
    }

    /// Builds the options for one call, isolating the group only when bounded.
    const fn options<'a>(
        &self,
        deadline: Option<Instant>,
        forward: bool,
        removed: &'a [&'a str],
    ) -> super::deadline::StreamOptions<'a> {
        super::deadline::StreamOptions {
            deadline,
            forward,
            removed_env: removed,
            isolate_process_group: deadline.is_some() && self.isolate_process_group,
        }
    }
}

impl CommandRunner for StreamingCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, self.options(None, true, &[]))
    }

    /// Runs the command without forwarding either stream.
    ///
    /// The host probe parses its output and must not print it, so this
    /// override keeps the same streaming capture machinery while staying
    /// quiet.
    fn run_captured(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, self.options(None, false, &[]))
    }

    fn run_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, self.options(None, true, removed))
    }

    fn run_captured_with_env(
        &self,
        program: &str,
        args: &[OsString],
        removed: &[&str],
    ) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, self.options(None, false, removed))
    }

    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, self.options(Some(deadline), true, &[]))
    }

    fn run_captured_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        Self::execute(program, args, self.options(Some(deadline), false, &[]))
    }
}
