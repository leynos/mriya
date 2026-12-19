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
use crate::sync::SyncError;

/// Spawns a thread that copies `reader` to this process's stderr (or stdout)
/// as it arrives while also capturing it.
///
/// The thread returns the captured text, decoded lossily as UTF-8, or a
/// `Spawn` error naming `program` when reading or writing fails.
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
    forward_stream_impl(reader, is_stderr, program, None)
}

/// Spawns a thread that forwards and captures `reader`, hiding the first
/// complete line equal to `hidden_line` from the forwarded bytes.
///
/// The complete stream, including the hidden line, is still returned as the
/// capture so the caller can classify the protocol and remove only that first
/// occurrence. Later lines equal to `hidden_line` are workload output and are
/// forwarded unchanged.
pub(crate) fn forward_stream_hiding_first_line(
    reader: impl Read + Send + 'static,
    is_stderr: bool,
    program: &str,
    hidden_line: &str,
) -> thread::JoinHandle<Result<String, SyncError>> {
    forward_stream_impl(reader, is_stderr, program, Some(hidden_line))
}

/// The shared forwarder body, with an optional line hidden from forwarded
/// output while capture remains complete.
fn forward_stream_impl(
    reader: impl Read + Send + 'static,
    is_stderr: bool,
    program: &str,
    hidden_line: Option<&str>,
) -> thread::JoinHandle<Result<String, SyncError>> {
    let program_name = program.to_owned();
    let mut hidden = hidden_line.map(ProtocolLineFilter::new);
    thread::spawn(move || {
        let mut buffer = [0_u8; 8192];
        let mut captured = Vec::new();
        let mut buffered_reader = BufReader::new(reader);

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
            let forwarded = forwarded_chunk(&mut hidden, chunk);
            if !forwarded.is_empty() {
                write_chunk(&forwarded, is_stderr, &program_name)?;
            }
            captured.extend_from_slice(chunk);
        }

        let tail = finish_forwarded(&mut hidden);
        if !tail.is_empty() {
            write_chunk(&tail, is_stderr, &program_name)?;
        }

        Ok(String::from_utf8_lossy(&captured).into_owned())
    })
}

/// Returns the bytes to forward for one chunk, applying the hidden-line filter
/// when one is installed.
fn forwarded_chunk(hidden: &mut Option<ProtocolLineFilter>, chunk: &[u8]) -> Vec<u8> {
    hidden
        .as_mut()
        .map_or_else(|| chunk.to_vec(), |filter| filter.forward(chunk))
}

/// Returns any held bytes to forward when the stream ends.
fn finish_forwarded(hidden: &mut Option<ProtocolLineFilter>) -> Vec<u8> {
    hidden
        .as_mut()
        .map_or_else(Vec::new, ProtocolLineFilter::finish)
}

/// Hides the first complete line equal to a protocol marker from a stream.
///
/// The guard frames each protocol marker with a leading newline so it remains
/// a complete line after unterminated SSH startup stderr. The filter holds one
/// line-start newline until the next line decides whether that newline was
/// framing; when the marker matches it drops the newline with the marker.
/// Holding only a newline and a possible marker prefix keeps ordinary output
/// streaming with its usual latency. Once the first matching line is seen the
/// filter never filters again, leaving any later workload line untouched.
struct ProtocolLineFilter {
    /// Marker plus its terminating newline.
    needle: Vec<u8>,
    /// Bytes at the start of the current line held while they may be a prefix.
    pending: Vec<u8>,
    /// Whether a line-start newline is held as possible marker framing.
    held_newline: bool,
    /// Whether the next byte starts a line that may match.
    at_line_start: bool,
    /// Whether the first matching line has already been hidden.
    matched: bool,
}

impl ProtocolLineFilter {
    /// Builds a filter for the complete line `line`.
    fn new(line: &str) -> Self {
        let mut needle = line.as_bytes().to_vec();
        needle.push(b'\n');
        Self {
            needle,
            pending: Vec::new(),
            held_newline: false,
            at_line_start: true,
            matched: false,
        }
    }

    /// Returns the bytes of `chunk` to forward after hiding the first marker.
    fn forward(&mut self, chunk: &[u8]) -> Vec<u8> {
        if self.matched {
            return chunk.to_vec();
        }
        let mut out = Vec::with_capacity(chunk.len());
        for &byte in chunk {
            self.forward_byte(byte, &mut out);
        }
        out
    }

    /// Forwards one byte while searching for the marker line.
    fn forward_byte(&mut self, byte: u8, out: &mut Vec<u8>) {
        if self.matched {
            out.push(byte);
            return;
        }
        if !self.pending.is_empty() {
            self.forward_pending_byte(byte, out);
            return;
        }
        if self.at_line_start {
            if byte == b'\n' {
                self.hold_newline(out);
                return;
            }
            self.pending.push(byte);
            if !self.needle.starts_with(&self.pending) {
                self.flush_mismatched(out);
            }
            return;
        }
        if byte == b'\n' {
            self.held_newline = true;
            self.at_line_start = true;
            return;
        }
        out.push(byte);
    }

    /// Emits an older held newline and holds `out`'s newline in its place.
    fn hold_newline(&mut self, out: &mut Vec<u8>) {
        if self.held_newline {
            out.push(b'\n');
        }
        self.held_newline = true;
    }

    /// Extends the held line-start prefix and decides whether it is the marker.
    fn forward_pending_byte(&mut self, byte: u8, out: &mut Vec<u8>) {
        self.pending.push(byte);
        if !self.needle.starts_with(&self.pending) {
            self.flush_mismatched(out);
        } else if self.pending.len() == self.needle.len() {
            self.consume_marker();
        }
    }

    /// Forwards a buffered prefix that stopped matching the marker.
    fn flush_mismatched(&mut self, out: &mut Vec<u8>) {
        if self.held_newline {
            out.push(b'\n');
            self.held_newline = false;
        }
        let ends_line = self.pending.last() == Some(&b'\n');
        if ends_line {
            self.pending.pop();
        }
        out.extend_from_slice(&self.pending);
        self.pending.clear();
        self.at_line_start = ends_line;
        if ends_line {
            self.held_newline = true;
        }
    }

    /// Records that the complete marker line was seen and dropped.
    fn consume_marker(&mut self) {
        self.pending.clear();
        self.held_newline = false;
        self.matched = true;
        self.at_line_start = true;
    }

    /// Flushes any held bytes when the stream ends.
    fn finish(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.held_newline {
            out.push(b'\n');
            self.held_newline = false;
        }
        out.extend_from_slice(&self.pending);
        self.pending.clear();
        out
    }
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

    result.map_err(|err| SyncError::Spawn {
        program: program.to_owned(),
        message: err.to_string(),
    })
}

/// Join a forwarder thread, mapping panics and stream errors to
/// [`SyncError::Spawn`].
///
/// Returns an empty string when no forwarder was spawned for the stream. With
/// a deadline, the wait is bounded: a descendant that inherited the output
/// pipe can keep it open after the direct child has exited, and joining
/// without a bound would let that descendant hold the attempt past its
/// lifetime.
pub(crate) fn join_forwarder(
    handle: Option<thread::JoinHandle<Result<String, SyncError>>>,
    wait: &ForwarderWait<'_>,
) -> Result<String, SyncError> {
    let Some(join_handle) = handle else {
        return Ok(String::new());
    };
    let Some(limit) = wait.deadline else {
        return join_captured(join_handle, wait);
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
    Ok(SyncError::DeadlineExceeded {
        program: wait.program.to_owned(),
        stop_note,
    })
}

/// The context a bounded forwarder join needs.
pub(crate) struct ForwarderWait<'a> {
    /// Command the forwarder belongs to.
    pub(crate) program: &'a str,
    /// Which stream the forwarder reads, for the panic message.
    pub(crate) stream_name: &'a str,
    /// Absolute deadline the join must not exceed.
    pub(crate) deadline: Option<Instant>,
}

/// Waits a short, bounded time for a forwarder after its pipes were closed.
///
/// A forwarder whose pipe is still held open is detached rather than joined:
/// the call has already reached its deadline and must return. Returns the
/// captured output and a cleanup note, which is non-empty when the forwarder
/// had to be detached and a descendant may still hold the pipe.
pub(crate) fn wait_for_forwarder(
    handle: thread::JoinHandle<Result<String, SyncError>>,
    wait: &ForwarderWait<'_>,
) -> Result<(String, String), SyncError> {
    let deadline = Instant::now() + FORWARDER_CLEANUP_GRACE;
    while !handle.is_finished() && Instant::now() < deadline {
        thread::sleep(DEADLINE_POLL_INTERVAL);
    }
    if handle.is_finished() {
        let captured = handle
            .join()
            .map_err(|_| forwarder_panicked(wait.program, wait.stream_name))??;
        return Ok((captured, String::new()));
    }
    Ok((
        String::new(),
        String::from(" (output forwarder did not finish; a descendant may remain alive)"),
    ))
}

/// Builds the error a panicked forwarder reports.
fn forwarder_panicked(program: &str, stream_name: &str) -> SyncError {
    SyncError::Spawn {
        program: program.to_owned(),
        message: format!("{stream_name} forwarder panicked"),
    }
}

/// How long a forwarder is given to finish after its process group is killed.
const FORWARDER_CLEANUP_GRACE: Duration = Duration::from_secs(1);

#[cfg(test)]
mod tests;
