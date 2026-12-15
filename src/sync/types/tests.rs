//! Unit tests for `forward_stream`'s end-of-file handling and capture.
//!
//! The behavioural suite drives real child processes, whose pipes reach end of
//! file only after the process exits. That exercises the ordinary path, but it
//! cannot show what happens when a zero-byte read is followed by another read:
//! a real pipe stays at end of file, so a comparison that kept reading would
//! spin there and the caller's join would never return. These cases drive the
//! forwarder with a scripted reader instead, so the read after end of file is
//! an error and a wrong comparison fails an assertion rather than hanging the
//! suite.
//!
//! A property test covers the capture itself: however the stream is chunked,
//! including empty chunks and chunks larger than the forwarder's buffer, the
//! captured text is the lossy UTF-8 decoding of the whole stream. The named
//! cases pin the boundaries a generator is least likely to reach on demand.
//!
//! Detaching a forwarder is tested with a handle whose recorded completion is
//! chosen directly, so both sides of the deadline comparison are exercised
//! without waiting for a real pipe to close.

use std::{
    collections::VecDeque,
    io::{self, Read},
    thread,
    time::{Duration, Instant},
};

use proptest::prelude::*;
use rstest::rstest;

use super::{Forwarded, ForwarderWait, collect_output, detach_forwarder, forward_stream};
use crate::sync::SyncError;

/// A forwarder that finished before the deadline keeps its captured text.
///
/// The forwarder records its completion before the deadline, but this thread
/// only observes it during the cleanup grace. The pipe was never held open
/// past the bound, so discarding the capture would report a failure the
/// deadline did not cause.
#[test]
fn detaching_keeps_a_completion_recorded_before_the_deadline() {
    let recorded = Instant::now();
    let limit = recorded + Duration::from_millis(10);
    let handle = thread::spawn(move || {
        // Return only after `limit`, so the completion is observed in the
        // grace window while the recorded instant stays before the deadline.
        thread::sleep(Duration::from_millis(50));
        Ok(Forwarded {
            text: String::from("captured"),
            finished_at: recorded,
        })
    });
    let wait = ForwarderWait {
        program: "ssh",
        stream_name: "stderr",
        deadline: Some(limit),
    };

    let captured = detach_forwarder(handle, &wait, limit).expect("the completion is in time");

    assert_eq!(captured, "captured");
}

/// A completion recorded after the deadline is still refused.
///
/// The forwarder finished inside the cleanup grace, so no descendant is
/// reported as a possible survivor, but the overrun remains a deadline error.
#[test]
fn detaching_refuses_a_completion_recorded_after_the_deadline() {
    let limit = Instant::now() + Duration::from_secs(10);
    let finished_at = limit + Duration::from_secs(1);
    let handle = thread::spawn(move || {
        Ok(Forwarded {
            text: String::from("late"),
            finished_at,
        })
    });
    let wait = ForwarderWait {
        program: "ssh",
        stream_name: "stderr",
        deadline: Some(limit),
    };

    match detach_forwarder(handle, &wait, limit) {
        Err(SyncError::DeadlineExceeded { stop_note, .. }) => assert!(
            stop_note.is_empty(),
            "a completion inside the grace period needs no survivor note: {stop_note:?}"
        ),
        other => panic!("expected SyncError::DeadlineExceeded, got {other:?}"),
    }
}

/// A forwarder that stays open is detached and reports the possible survivor.
///
/// The handle outlives the cleanup grace, so the call must return without
/// joining it and warn that a descendant may still hold the pipe.
#[test]
fn detaching_reports_a_forwarder_that_stays_open() {
    let limit = Instant::now();
    let handle = thread::spawn(|| {
        thread::sleep(Duration::from_secs(5));
        Ok(Forwarded {
            text: String::from("late"),
            finished_at: Instant::now(),
        })
    });
    let wait = ForwarderWait {
        program: "ssh",
        stream_name: "stderr",
        deadline: Some(limit),
    };

    match detach_forwarder(handle, &wait, limit) {
        Err(SyncError::DeadlineExceeded { stop_note, .. }) => assert!(
            stop_note.contains("descendant may remain alive"),
            "a forwarder still open must report the possible survivor: {stop_note:?}"
        ),
        other => panic!("expected SyncError::DeadlineExceeded, got {other:?}"),
    }
}

/// A stdout error with an empty note keeps the stderr survivor warning.
#[test]
fn collect_output_merges_the_other_streams_cleanup_note() {
    let stdout = Err(SyncError::DeadlineExceeded {
        program: String::from("ssh"),
        stop_note: String::new(),
    });
    let stderr = Err(SyncError::DeadlineExceeded {
        program: String::from("ssh"),
        stop_note: String::from(
            " (output forwarder did not finish; a descendant may remain alive)",
        ),
    });

    let err = collect_output(None, stdout, stderr).expect_err("both joins failed");

    match err {
        SyncError::DeadlineExceeded { stop_note, .. } => assert!(
            stop_note.contains("descendant may remain alive"),
            "the stderr warning must survive the stdout error: {stop_note:?}"
        ),
        other => panic!("expected SyncError::DeadlineExceeded, got {other:?}"),
    }
}

/// One scripted outcome for a [`ScriptedReader`] read call.
enum ReadStep {
    /// Supply these bytes, continuing across reads until they are exhausted.
    Bytes(Vec<u8>),
    /// Report end of file.
    EndOfFile,
    /// Fail with this message.
    Failed(&'static str),
}

/// An owned reader that replays a fixed script of read outcomes.
///
/// The forwarder takes the reader by value and reads from its own thread, so
/// the double owns its script and satisfies `Read + Send + 'static`. A scripted
/// chunk may be longer than the caller's buffer; the unread remainder stays
/// pending and is returned by the next read, as `Read` requires. An empty chunk
/// is skipped rather than reported as a zero-byte read, which would mean end of
/// file. Running past the end of the script is an error rather than a panic: a
/// read the script did not expect surfaces as the forwarder's own `Spawn`
/// error, which the assertion reports.
struct ScriptedReader {
    steps: VecDeque<ReadStep>,
    pending: VecDeque<u8>,
}

impl ScriptedReader {
    /// Builds a reader that replays `steps` in order.
    #[must_use]
    fn new(steps: impl IntoIterator<Item = ReadStep>) -> Self {
        Self {
            steps: steps.into_iter().collect(),
            pending: VecDeque::new(),
        }
    }

    /// Copies up to one buffer's worth of the pending chunk.
    fn take_pending(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.pending.make_contiguous();
        let count = self.pending.len().min(buffer.len());
        let (contiguous, _) = self.pending.as_slices();
        let source = contiguous
            .get(..count)
            .ok_or_else(|| io::Error::other("scripted payload is not addressable"))?;
        let target = buffer
            .get_mut(..count)
            .ok_or_else(|| io::Error::other("read buffer is not addressable"))?;
        target.copy_from_slice(source);
        self.pending.drain(..count);
        Ok(count)
    }
}

impl Read for ScriptedReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.pending.is_empty() {
            match self.steps.pop_front() {
                Some(ReadStep::Bytes(bytes)) => self.pending = bytes.into(),
                Some(ReadStep::EndOfFile) => return Ok(0),
                Some(ReadStep::Failed(message)) => return Err(io::Error::other(message)),
                None => return Err(io::Error::other("scripted reader exhausted")),
            }
        }
        self.take_pending(buffer)
    }
}

/// Forwards a scripted sequence and returns its capture.
///
/// The script always ends with end of file and then a failing read, so a
/// forwarder that keeps reading after end of file reports the failure instead
/// of spinning.
fn capture_steps(steps: impl IntoIterator<Item = ReadStep>) -> Result<String, SyncError> {
    let reader = ScriptedReader::new(steps.into_iter().chain([
        ReadStep::EndOfFile,
        ReadStep::Failed("read after end of file"),
    ]));

    forward_stream(reader, false, "scripted-reader", false)
        .join()
        .expect("forwarder thread should not panic")
        .map(|forwarded| forwarded.text)
}

/// A zero-byte read is end of file, and the forwarder must stop there.
///
/// The read after end of file fails, so a forwarder that treats `0` as "keep
/// reading" cannot spin: it returns the scripted failure as
/// [`SyncError::Spawn`], and this assertion fails promptly instead of the suite
/// hanging at the join.
#[rstest]
fn zero_byte_read_ends_the_forwarder() {
    assert_eq!(
        capture_steps(std::iter::empty::<ReadStep>()),
        Ok(String::new())
    );
}

/// A payload is captured in full, and the end of file that follows ends it.
///
/// A forwarder that breaks on a non-zero read instead of a zero one returns an
/// empty capture before it writes anything, so the equality fails without
/// waiting for the scripted error that follows end of file.
#[rstest]
fn payload_is_captured_before_end_of_file() {
    let payload = b"forwarded output".to_vec();

    assert_eq!(
        capture_steps([ReadStep::Bytes(payload.clone())]),
        Ok(String::from_utf8_lossy(&payload).into_owned())
    );
}

/// A chunk larger than the forwarder's buffer is captured without loss.
///
/// The forwarder reads through an 8 KiB `BufReader`, so a 9,000-byte chunk
/// spans two reads and exercises the reader's remainder handling.
#[rstest]
fn payload_larger_than_the_read_buffer_is_captured() {
    let payload = vec![b'x'; 9_000];

    assert_eq!(
        capture_steps([ReadStep::Bytes(payload.clone())]),
        Ok(String::from_utf8_lossy(&payload).into_owned())
    );
}

/// An empty chunk is skipped rather than mistaken for end of file.
#[rstest]
fn empty_chunks_do_not_end_the_stream() {
    assert_eq!(
        capture_steps([
            ReadStep::Bytes(Vec::new()),
            ReadStep::Bytes(b"after-empty".to_vec()),
        ]),
        Ok(String::from("after-empty"))
    );
}

proptest! {
    /// The capture is the whole stream, however the stream is chunked.
    ///
    /// The generated chunks include empty payloads and chunks larger than the
    /// forwarder's buffer, so each case also exercises the reader's remainder
    /// handling. Chunks are valid UTF-8 because the forwarder writes them to
    /// the process stdout, and cargo-mutants reads a mutant's captured output
    /// as UTF-8; arbitrary bytes would make its log unreadable. The scripted
    /// error after end of file keeps a wrong comparison from spinning.
    #[test]
    fn capture_is_the_concatenation_of_chunks(
        chunks in prop::collection::vec(
            prop::collection::vec(any::<char>(), 0..=12_000)
                .prop_map(|chars| chars.into_iter().collect::<String>()),
            0..=6,
        ),
    ) {
        let expected = chunks.concat();
        let captured = capture_steps(
            chunks
                .into_iter()
                .map(|chunk| ReadStep::Bytes(chunk.into_bytes())),
        );

        prop_assert_eq!(captured, Ok(expected));
    }
}
