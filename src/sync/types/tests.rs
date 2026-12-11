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

use std::{
    collections::VecDeque,
    io::{self, Read},
    time::{Duration, Instant},
};

use proptest::prelude::*;
use rstest::rstest;

use super::process::{
    ForwarderWait,
    collect_output,
    completed_in_time,
    forward_stream,
    join_forwarder,
    wait_for_forwarder,
};
use crate::{
    cancel::{CancelHandle, Signal},
    sync::SyncError,
};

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

/// Builds an already-finished forwarder and the wait that observes it.
fn finished_forwarder(
    deadline: Instant,
) -> (
    std::thread::JoinHandle<Result<String, SyncError>>,
    ForwarderWait<'static>,
) {
    let handle = std::thread::spawn(|| Ok(String::from("captured")));
    while !handle.is_finished() {
        std::thread::yield_now();
    }
    let wait = ForwarderWait {
        program: "scripted",
        stream_name: "stdout",
        deadline: Some(deadline),
        scope: None,
    };
    (handle, wait)
}

/// A finished forwarder observed inside the deadline yields its capture.
#[test]
fn a_finished_forwarder_before_the_deadline_is_accepted() {
    let (handle, wait) = finished_forwarder(Instant::now() + Duration::from_secs(30));

    let captured = join_forwarder(Some(handle), &wait)
        .expect("a finished forwarder inside the deadline should be accepted");
    assert_eq!(captured, "captured");
}

/// A finished forwarder observed at the deadline is rejected.
///
/// This is the branch the polling loop could otherwise accept without a kill:
/// the forwarder is already finished when the deadline check runs.
#[test]
fn a_finished_forwarder_observed_at_the_deadline_is_rejected() {
    let (handle, wait) = finished_forwarder(Instant::now());

    assert!(
        matches!(
            join_forwarder(Some(handle), &wait),
            Err(SyncError::DeadlineExceeded { .. })
        ),
        "an observation at the deadline must not be a success"
    );
}

/// A forwarder still holding its pipe is detached with the survivor warning.
///
/// The thread waits on a channel that the test releases only after the
/// assertion, so no real descendant or scheduling delay is involved. The
/// integration tests in `sync::tests::streaming` cannot prove this note
/// deterministically: their absolute deadline may expire before the child is
/// spawned, and the runner then correctly returns an empty note.
#[test]
fn a_forwarder_that_never_finishes_is_detached_with_a_warning() {
    let (sender, receiver) = std::sync::mpsc::channel::<()>();
    let handle = std::thread::spawn(move || {
        // The receive error is expected: the test drops the sender to release
        // the thread after the assertion.
        let _received = receiver.recv();
        Ok::<String, SyncError>(String::from("late"))
    });
    let wait = ForwarderWait {
        program: "scripted",
        stream_name: "stdout",
        deadline: None,
        scope: None,
    };

    let (captured, stop_note) =
        wait_for_forwarder(handle, &wait).expect("the bounded wait itself should succeed");

    assert!(
        captured.is_empty(),
        "a detached forwarder has no capture to report"
    );
    assert!(
        stop_note.contains("descendant may remain alive"),
        "the survivor warning must be reported: {stop_note:?}"
    );
    // Releasing the sender lets the parked thread finish instead of leaking it
    // for the rest of the test binary's life.
    drop(sender);
}

/// A cancelled scope bounds an otherwise unbounded join.
///
/// The parked thread holds its pipe until the test releases it after the
/// assertion, so the survivor warning is proven without a real descendant.
#[test]
fn a_cancelled_scope_detaches_an_unbounded_forwarder() {
    let (sender, receiver) = std::sync::mpsc::channel::<()>();
    let handle = std::thread::spawn(move || {
        let _received = receiver.recv();
        Ok::<String, SyncError>(String::from("late"))
    });
    let (cancel, cancellation) = CancelHandle::channel();
    cancel.cancel(Signal::Interrupt);
    let wait = ForwarderWait {
        program: "scripted",
        stream_name: "stdout",
        deadline: None,
        scope: cancellation.scope(),
    };

    let started = Instant::now();
    let error = join_forwarder(Some(handle), &wait).expect_err("a detached drain is an error");

    assert!(
        started.elapsed() < Duration::from_secs(5),
        "cancellation must bound the drain"
    );
    match error {
        SyncError::DeadlineExceeded { stop_note, .. } => assert!(
            stop_note.contains("descendant may remain alive"),
            "the survivor warning must be reported: {stop_note:?}"
        ),
        other => panic!("expected SyncError::DeadlineExceeded, got {other:?}"),
    }
    drop(sender);
}

/// A forwarder that finishes inside the cleanup grace is joined normally.
#[test]
fn a_forwarder_finishing_within_the_grace_is_joined() {
    let handle = std::thread::spawn(|| Ok::<String, SyncError>(String::from("captured")));
    let wait = ForwarderWait {
        program: "scripted",
        stream_name: "stdout",
        deadline: None,
        scope: None,
    };

    let (captured, stop_note) =
        wait_for_forwarder(handle, &wait).expect("the graceful join should succeed");

    assert_eq!(captured, "captured");
    assert!(
        stop_note.is_empty(),
        "a joined forwarder needs no survivor warning: {stop_note:?}"
    );
}

/// A completion observed strictly before the deadline is accepted; one
/// observed at or after it is not.
#[rstest]
#[case::before(9, 10, true)]
#[case::at_the_deadline(10, 10, false)]
#[case::after(11, 10, false)]
fn completion_is_accepted_only_before_the_deadline(
    #[case] observed_ms: u64,
    #[case] deadline_ms: u64,
    #[case] expected: bool,
) {
    let base = Instant::now();

    assert_eq!(
        completed_in_time(
            base + Duration::from_millis(observed_ms),
            base + Duration::from_millis(deadline_ms)
        ),
        expected
    );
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

    forward_stream(reader, false, "scripted-reader")
        .join()
        .expect("forwarder thread should not panic")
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
