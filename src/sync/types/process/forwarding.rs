//! Stream-forwarding threads and their bounded joins.
//!
//! Each child stream is copied to this process's matching stream while also
//! being captured. The join is bounded so a descendant that inherited a pipe
//! cannot hold the attempt open indefinitely.

use std::{
    collections::VecDeque,
    io::{BufReader, Read, Write},
    thread,
    time::{Duration, Instant},
};

use super::{DEADLINE_POLL_INTERVAL, completed_in_time};
use crate::sync::{SyncError, registry::scope_cancelled};

/// The retained tail of one forwarded stream.
///
/// `text` is decoded from the retained bytes only. When `truncated` is true,
/// the first retained byte may be in the middle of a UTF-8 character, so
/// `text` can start with the replacement character `U+FFFD`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CaptureOutcome {
    /// Retained stream tail, decoded lossily as UTF-8.
    pub(crate) text: String,
    /// Whether any bytes were discarded from the start of the capture.
    pub(crate) truncated: bool,
}

/// Spawns a thread that copies `reader` to `writer` as it arrives while also
/// retaining at most `capture_limit` trailing bytes.
///
/// Every chunk is written and flushed to `writer` unchanged. The capture keeps
/// the most recent `capture_limit` bytes, so memory use is bounded while the
/// full stream still reaches `writer`. A limit of `usize::MAX` retains the
/// whole stream and never reports truncation.
///
/// The thread returns the retained capture, decoded lossily as UTF-8, or a
/// [`SyncError::Forwarding`] error naming `program` when reading or writing
/// fails.
///
/// The production writer locks the process stream per call, never across a
/// blocking read. Holding stdout and stderr locks for the whole forwarder lets
/// two concurrent bounded calls deadlock: each can hold one stream while
/// waiting for the other, and the waiting children then block on full pipes.
pub(crate) fn forward_stream<W: Write + Send + 'static>(
    reader: impl Read + Send + 'static,
    mut writer: W,
    program: &str,
    capture_limit: usize,
) -> thread::JoinHandle<Result<CaptureOutcome, SyncError>> {
    let program_name = program.to_owned();
    thread::spawn(move || {
        let mut buffer = [0_u8; 8192];
        let mut captured = TailBuffer::new(capture_limit);
        let mut buffered_reader = BufReader::new(reader);

        loop {
            let read = buffered_reader
                .read(&mut buffer)
                .map_err(|err| SyncError::Forwarding {
                    program: program_name.clone(),
                    message: err.to_string(),
                })?;

            if read == 0 {
                break;
            }

            let (chunk, _) = buffer.split_at(read);
            writer
                .write_all(chunk)
                .and_then(|()| writer.flush())
                .map_err(|err| SyncError::Forwarding {
                    program: program_name.clone(),
                    message: err.to_string(),
                })?;
            captured.push(chunk);
        }

        Ok(CaptureOutcome {
            text: captured.text(),
            truncated: captured.truncated(),
        })
    })
}

/// A bounded buffer that retains the most recent bytes of a stream.
///
/// The total number of bytes seen is tracked separately from the retained
/// bytes, so a stream that exceeds the limit is reported as truncated even
/// when the retained tail is later overwritten by a shorter chunk. Retained
/// bytes live in a deque so discarding the oldest bytes is O(discarded)
/// rather than shifting a full buffer on every read.
struct TailBuffer {
    /// Maximum bytes to retain.
    limit: usize,
    /// Retained bytes, oldest first.
    data: VecDeque<u8>,
    /// Total bytes seen, saturating at `usize::MAX`.
    total_bytes: usize,
}

impl TailBuffer {
    /// Creates an empty buffer retaining at most `limit` bytes.
    const fn new(limit: usize) -> Self {
        Self {
            limit,
            data: VecDeque::new(),
            total_bytes: 0,
        }
    }

    /// Appends `chunk` and discards the oldest bytes beyond the limit.
    fn push(&mut self, chunk: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(chunk.len());
        if self.limit == 0 {
            return;
        }
        if chunk.len() >= self.limit {
            let (_, tail) = chunk.split_at(chunk.len().saturating_sub(self.limit));
            self.data.clear();
            self.data.extend(tail);
            return;
        }
        let overflow = self
            .data
            .len()
            .saturating_add(chunk.len())
            .saturating_sub(self.limit);
        if overflow > 0 {
            self.data.drain(..overflow);
        }
        self.data.extend(chunk);
    }

    /// Returns whether more bytes were seen than the buffer retains.
    const fn truncated(&self) -> bool { self.total_bytes > self.limit }

    /// Returns the retained bytes decoded lossily as UTF-8.
    fn text(&mut self) -> String {
        String::from_utf8_lossy(self.data.make_contiguous()).into_owned()
    }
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
    handle: Option<thread::JoinHandle<Result<CaptureOutcome, SyncError>>>,
    wait: &ForwarderWait<'_>,
) -> Result<CaptureOutcome, SyncError> {
    let Some(join_handle) = handle else {
        return Ok(CaptureOutcome::default());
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
    handle: thread::JoinHandle<Result<CaptureOutcome, SyncError>>,
    wait: &ForwarderWait<'_>,
) -> Result<CaptureOutcome, SyncError> {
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
    handle: thread::JoinHandle<Result<CaptureOutcome, SyncError>>,
    wait: &ForwarderWait<'_>,
) -> Result<CaptureOutcome, SyncError> {
    let (captured, stop_note) = wait_for_forwarder(handle, wait)?;
    if stop_note.is_empty() {
        return Ok(captured);
    }
    Err(SyncError::Cancelled {
        program: wait.program.to_owned(),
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
    handle: thread::JoinHandle<Result<CaptureOutcome, SyncError>>,
    wait: &ForwarderWait<'_>,
    limit: Instant,
) -> Result<CaptureOutcome, SyncError> {
    if completed_in_time(Instant::now(), limit) {
        return join_captured(handle, wait);
    }
    Err(forwarder_deadline_error(handle, wait)?)
}

/// Joins a forwarder and returns its captured output.
fn join_captured(
    handle: thread::JoinHandle<Result<CaptureOutcome, SyncError>>,
    wait: &ForwarderWait<'_>,
) -> Result<CaptureOutcome, SyncError> {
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
    handle: thread::JoinHandle<Result<CaptureOutcome, SyncError>>,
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
    handle: thread::JoinHandle<Result<CaptureOutcome, SyncError>>,
    wait: &ForwarderWait<'_>,
) -> Result<(CaptureOutcome, String), SyncError> {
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
        CaptureOutcome::default(),
        String::from(" (output forwarder did not finish; a descendant may remain alive)"),
    ))
}

/// Builds the error a panicked forwarder reports.
fn forwarder_panicked(program: &str, stream_name: &str) -> SyncError {
    SyncError::Forwarding {
        program: program.to_owned(),
        message: format!("{stream_name} forwarder panicked"),
    }
}

/// How long a forwarder is given to finish after its process group is killed.
const FORWARDER_CLEANUP_GRACE: Duration = Duration::from_secs(1);
