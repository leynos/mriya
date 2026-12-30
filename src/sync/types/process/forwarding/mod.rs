//! Stream-forwarding threads and their bounded joins.
//!
//! Each child stream is copied to this process's matching stream while also
//! being captured. The join is bounded so a descendant that inherited a pipe
//! cannot hold the attempt open indefinitely.

use std::{
    io::{BufReader, Read, Write},
    thread,
    time::{Duration, Instant},
};

use super::{DEADLINE_POLL_INTERVAL, completed_in_time};
use crate::sync::{SyncError, registry::scope_cancelled};

mod completion;
use completion::{CompletionFilter, StreamBytes, StreamEnd};

/// Spawns a thread that copies `reader` to this process's stderr (or stdout)
/// as it arrives while also capturing it.
///
/// The thread returns the captured text, decoded lossily as UTF-8, or a
/// [`SyncError::Forwarding`] error naming `program` when reading or writing
/// fails.
///
/// The process stream's lock is taken per chunk, never across a blocking read.
/// Holding stdout and stderr locks for the whole forwarder lets two concurrent
/// bounded calls deadlock: each can hold one stream while waiting for the
/// other, and the waiting children then block on full pipes.
pub(crate) fn forward_stream(
    reader: impl Read + Send + 'static,
    is_stderr: bool,
    program: &str,
) -> thread::JoinHandle<Result<String, SyncError>> {
    forward_stream_with_completion(reader, is_stderr, program, None)
}

/// Spawns a forwarder that consumes a completion record for `nonce` from the
/// displayed stderr while still capturing it for verification.
///
/// The workload's own bytes are forwarded unchanged. Only the exact control
/// record for this invocation is withheld from the local display stream. A
/// stream error after some bytes were captured still returns those bytes as
/// `Err(SyncError::Forwarding { captured, .. })`, so a caller can preserve the
/// output and keep the error detail.
pub(crate) fn forward_stream_with_completion(
    reader: impl Read + Send + 'static,
    is_stderr: bool,
    program: &str,
    completion_nonce: Option<String>,
) -> thread::JoinHandle<Result<String, SyncError>> {
    let program_name = program.to_owned();
    thread::spawn(move || {
        let mut buffered_reader = BufReader::new(reader);
        let mut state = ForwardState {
            program: program_name,
            is_stderr,
            captured: Vec::new(),
            filter: completion_nonce
                .filter(|_| is_stderr)
                .map(|nonce| CompletionFilter::new(&nonce)),
        };
        match state.pump(&mut buffered_reader) {
            Ok(()) => Ok(state.captured_text()),
            Err(error) => Err(error.with_captured(&state.captured)),
        }
    })
}

/// State owned by one stream-forwarding thread.
struct ForwardState {
    /// Program name used in forwarding errors.
    program: String,
    /// Whether this stream is the child's stderr.
    is_stderr: bool,
    /// Bytes captured from the child stream.
    captured: Vec<u8>,
    /// Completion filter when stderr carries a control record.
    filter: Option<CompletionFilter>,
}

impl ForwardState {
    /// Copies every chunk from `reader`, forwarding visible bytes as they
    /// arrive.
    fn pump<R: Read>(&mut self, reader: &mut R) -> Result<(), SyncError> {
        let mut buffer = [0_u8; 8192];
        loop {
            let read = reader
                .read(&mut buffer)
                .map_err(|err| SyncError::Forwarding {
                    program: self.program.clone(),
                    message: err.to_string(),
                    captured: self.captured_text(),
                })?;
            if read == 0 {
                break;
            }
            let (chunk, _) = buffer.split_at(read);
            self.captured.extend_from_slice(chunk);
            self.forward_chunk(chunk)?;
        }
        self.flush_completion()
    }

    /// Returns the captured bytes decoded lossily as UTF-8.
    fn captured_text(&self) -> String { String::from_utf8_lossy(&self.captured).into_owned() }

    /// Forwards one chunk after filtering any control record.
    fn forward_chunk(&mut self, chunk: &[u8]) -> Result<(), SyncError> {
        match self.filter.as_mut() {
            Some(active) => {
                let visible = active.consume(StreamBytes::new(chunk), StreamEnd::Open);
                write_if_visible(&visible, self.is_stderr, &self.program)
            }
            None => write_chunk(chunk, self.is_stderr, &self.program),
        }
    }

    /// Flushes bytes still held by the completion filter at end of stream.
    fn flush_completion(&mut self) -> Result<(), SyncError> {
        let Some(active) = self.filter.as_mut() else {
            return Ok(());
        };
        let visible = active.consume(StreamBytes::new(&[]), StreamEnd::Eof);
        write_if_visible(&visible, self.is_stderr, &self.program)
    }
}

/// Writes `chunk` to the matching local stream when it is non-empty.
fn write_if_visible(chunk: &[u8], is_stderr: bool, program: &str) -> Result<(), SyncError> {
    if chunk.is_empty() {
        return Ok(());
    }
    write_chunk(chunk, is_stderr, program)
}

/// Writes and flushes one chunk to the selected process stream.
///
/// The lock lives only for this call, so the forwarder never holds a stream
/// lock while waiting for the next read.
fn write_chunk(chunk: &[u8], is_stderr: bool, program: &str) -> Result<(), SyncError> {
    let result = if is_stderr {
        let mut stream = std::io::stderr().lock();
        stream.write_all(chunk).and_then(|()| stream.flush())
    } else {
        let mut stream = std::io::stdout().lock();
        stream.write_all(chunk).and_then(|()| stream.flush())
    };

    result.map_err(|err| SyncError::Forwarding {
        program: program.to_owned(),
        message: err.to_string(),
        captured: String::new(),
    })
}

/// Join a forwarder thread, mapping panics and stream errors to
/// [`SyncError::Forwarding`].
///
/// Returns an empty string when no forwarder was spawned for the stream. With
/// a deadline, the wait is bounded. Without one, it is still bounded once the
/// operation's scope is cancelled: a descendant that inherited an output pipe
/// can keep it open after the direct child was killed, and an unbounded join
/// would hold the caller inside the drain instead of letting it clean up.
pub(crate) fn join_forwarder(
    handle: Option<thread::JoinHandle<Result<String, SyncError>>>,
    wait: &ForwarderWait<'_>,
) -> Result<String, SyncError> {
    let Some(join_handle) = handle else {
        return Ok(String::new());
    };
    let Some(limit) = wait.deadline else {
        return join_unbounded_or_cancelled(join_handle, wait);
    };
    loop {
        if join_handle.is_finished() {
            return finish_or_timeout(join_handle, wait, limit);
        }
        let now = Instant::now();
        if now >= limit {
            return Err(forwarder_deadline_error(join_handle, wait)?);
        }
        thread::sleep((limit - now).min(DEADLINE_POLL_INTERVAL));
    }
}

/// Joins a forwarder with no deadline, bounded by the operation's cancellation.
///
/// Polling rather than blocking lets the join notice that the scope was
/// cancelled. Once it is, the forwarder gets the same short grace as a
/// deadline-bound drain; if it finishes inside that grace, its captured output
/// is returned. A descendant that still holds the pipe is detached with the
/// survivor note rather than joined forever.
fn join_unbounded_or_cancelled(
    handle: thread::JoinHandle<Result<String, SyncError>>,
    wait: &ForwarderWait<'_>,
) -> Result<String, SyncError> {
    loop {
        if handle.is_finished() {
            return join_captured(handle, wait);
        }
        if scope_cancelled(wait.scope) {
            return detach_cancelled(handle, wait);
        }
        thread::sleep(DEADLINE_POLL_INTERVAL);
    }
}

/// Detaches a forwarder once its scope is cancelled, keeping any survivor note.
///
/// Cancellation is not a deadline: no lifetime was declared, so the error is
/// [`SyncError::Cancelled`] rather than [`SyncError::DeadlineExceeded`]. A
/// forwarder that finishes inside the cleanup grace still yields its captured
/// output, and only a detached one reports the possible survivor.
fn detach_cancelled(
    handle: thread::JoinHandle<Result<String, SyncError>>,
    wait: &ForwarderWait<'_>,
) -> Result<String, SyncError> {
    let (captured, stop_note) = wait_for_forwarder(handle, wait)?;
    if stop_note.is_empty() {
        return Ok(captured);
    }
    Err(SyncError::Cancelled {
        program: wait.program.to_owned(),
        reason: crate::run_control::StopReason::Interrupted,
        stop_note,
    })
}

/// Builds the deadline error that carries a forwarder's survivor note.
fn deadline_error(wait: &ForwarderWait<'_>, stop_note: String) -> SyncError {
    SyncError::DeadlineExceeded {
        program: wait.program.to_owned(),
        stop_note,
    }
}

/// Returns the captured output of a forwarder that finished before `limit`, or
/// the deadline error after detaching it.
fn finish_or_timeout(
    handle: thread::JoinHandle<Result<String, SyncError>>,
    wait: &ForwarderWait<'_>,
    limit: Instant,
) -> Result<String, SyncError> {
    if completed_in_time(Instant::now(), limit) {
        return join_captured(handle, wait);
    }
    Err(forwarder_deadline_error(handle, wait)?)
}

/// Joins a forwarder and returns its captured output.
fn join_captured(
    handle: thread::JoinHandle<Result<String, SyncError>>,
    wait: &ForwarderWait<'_>,
) -> Result<String, SyncError> {
    handle
        .join()
        .map_err(|_| forwarder_panicked(wait.program, wait.stream_name))?
}

/// Detaches a forwarder at the deadline and builds the error that reports it.
///
/// The direct child has already been reaped, so its process-group ID may have
/// been reused; this never signals the group. A descendant that still holds the
/// pipe can survive, and the cleanup note reports that possibility.
fn forwarder_deadline_error(
    handle: thread::JoinHandle<Result<String, SyncError>>,
    wait: &ForwarderWait<'_>,
) -> Result<SyncError, SyncError> {
    let (_captured, stop_note) = wait_for_forwarder(handle, wait)?;
    Ok(deadline_error(wait, stop_note))
}

/// The context a bounded forwarder join needs.
pub(crate) struct ForwarderWait<'a> {
    /// Command the forwarder belongs to.
    pub(crate) program: &'a str,
    /// Which stream the forwarder reads, for the panic message.
    pub(crate) stream_name: &'a str,
    /// Absolute deadline the join must not exceed.
    pub(crate) deadline: Option<Instant>,
    /// Operation scope whose cancellation bounds an otherwise unbounded join.
    pub(crate) scope: Option<u64>,
}

/// Waits a short, bounded time for a forwarder after its pipes were closed.
///
/// A forwarder whose pipe is still held open is detached rather than joined:
/// the call has already reached its deadline or been cancelled and must
/// return. Returns the captured output and a cleanup note, which is non-empty
/// when the forwarder had to be detached and a descendant may still hold the
/// pipe.
pub(crate) fn wait_for_forwarder(
    handle: thread::JoinHandle<Result<String, SyncError>>,
    wait: &ForwarderWait<'_>,
) -> Result<(String, String), SyncError> {
    let deadline = Instant::now() + FORWARDER_CLEANUP_GRACE;
    while !handle.is_finished() && Instant::now() < deadline {
        thread::sleep(DEADLINE_POLL_INTERVAL);
    }
    if handle.is_finished() {
        return match handle.join() {
            Err(_) => Err(forwarder_panicked(wait.program, wait.stream_name)),
            Ok(Ok(captured)) => Ok((captured, String::new())),
            Ok(Err(error)) => Ok((error.captured().to_owned(), format!(" ({error})"))),
        };
    }
    Ok((
        String::new(),
        String::from(" (output forwarder did not finish; a descendant may remain alive)"),
    ))
}

/// Builds the error a panicked forwarder reports.
fn forwarder_panicked(program: &str, stream_name: &str) -> SyncError {
    SyncError::Forwarding {
        program: program.to_owned(),
        message: format!("{stream_name} forwarder panicked"),
        captured: String::new(),
    }
}

/// How long a forwarder is given to finish after its process group is killed.
const FORWARDER_CLEANUP_GRACE: Duration = Duration::from_secs(1);

#[cfg(test)]
mod completion_tests;
