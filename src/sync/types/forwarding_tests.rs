//! Scripted-reader tests for the streaming forwarder's capture bounds.
//!
//! The behavioural suite drives real child processes, whose pipes reach end of
//! file only after the process exits. These cases drive the forwarder with a
//! scripted reader instead, so the read after end of file is an error and a
//! wrong comparison fails an assertion rather than hanging the suite. A
//! property test covers the capture itself: however the stream is chunked,
//! including empty chunks and chunks larger than the forwarder's buffer, the
//! captured text is the lossy UTF-8 decoding of the whole stream. The named
//! cases pin the boundaries a generator is least likely to reach on demand.

use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    sync::{Arc, Mutex},
};

use proptest::prelude::*;
use rstest::rstest;

use super::process::{CaptureOutcome, forward_stream};
use crate::sync::SyncError;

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

/// A writer that records every byte forwarded to it, for tests.
#[derive(Clone, Debug, Default)]
struct RecordingWriter {
    /// Bytes received so far.
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl RecordingWriter {
    /// Returns the bytes written so far.
    fn contents(&self) -> Vec<u8> {
        self.bytes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl Write for RecordingWriter {
    fn write(&mut self, chunk: &[u8]) -> io::Result<usize> {
        self.bytes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(chunk);
        Ok(chunk.len())
    }

    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

/// Forwards `steps` through a recording writer with `limit` and returns the
/// forwarded bytes and the capture.
fn capture_with_limit(
    steps: impl IntoIterator<Item = ReadStep>,
    limit: usize,
) -> (Vec<u8>, CaptureOutcome) {
    let reader = ScriptedReader::new(steps.into_iter().chain([
        ReadStep::EndOfFile,
        ReadStep::Failed("read after end of file"),
    ]));
    let writer = RecordingWriter::default();
    let captured = forward_stream(reader, writer.clone(), "scripted-reader", limit)
        .join()
        .expect("forwarder thread should not panic")
        .expect("forwarding should succeed");
    (writer.contents(), captured)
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

    forward_stream(reader, io::sink(), "scripted-reader", usize::MAX)
        .join()
        .expect("forwarder thread should not panic")
        .map(|captured| captured.text)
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

/// A payload larger than the limit reaches the writer byte for byte, while
/// the capture retains only the tail and reports truncation.
#[rstest]
fn oversized_payload_is_fully_forwarded_and_tail_captured() {
    let payload = b"0123456789abcdefghij".repeat(10);
    let limit = 32;

    let (forwarded, captured) = capture_with_limit([ReadStep::Bytes(payload.clone())], limit);

    assert_eq!(forwarded, payload, "every byte must reach the writer");
    assert!(captured.truncated, "a payload over the limit is truncated");
    let expected_tail = String::from_utf8_lossy(
        payload
            .get(payload.len().saturating_sub(limit)..)
            .expect("the tail is inside the payload"),
    )
    .into_owned();
    assert_eq!(captured.text, expected_tail);
    assert!(
        captured.text.len() <= limit,
        "the retained tail must not exceed the limit: {}",
        captured.text.len()
    );
}

/// A payload at or below the limit is retained unchanged and not marked
/// truncated.
#[rstest]
#[case::below(16, 32)]
#[case::exactly_at_the_limit(32, 32)]
fn payload_within_the_limit_is_retained_unchanged(#[case] length: usize, #[case] limit: usize) {
    let payload = vec![b'a'; length];

    let (forwarded, captured) = capture_with_limit([ReadStep::Bytes(payload.clone())], limit);

    assert_eq!(forwarded, payload);
    assert!(!captured.truncated, "the payload fits within the limit");
    assert_eq!(captured.text, String::from_utf8_lossy(&payload));
}

/// Invalid UTF-8 is forwarded byte for byte while the lossy capture decodes
/// only the retained tail.
#[rstest]
fn invalid_utf8_is_forwarded_unchanged() {
    let payload = vec![0xff, 0xfe, b'a', 0x80, b'b'];

    let (forwarded, captured) = capture_with_limit([ReadStep::Bytes(payload.clone())], 4);

    assert_eq!(forwarded, payload, "the writer must see the raw bytes");
    assert!(captured.truncated, "five bytes exceed a four-byte limit");
    let tail = payload
        .get(1..)
        .expect("the retained tail is inside the payload");
    assert_eq!(captured.text, String::from_utf8_lossy(tail));
}

/// A retained tail that begins in the middle of a multi-byte character starts
/// with the replacement character, as documented on the capture.
#[rstest]
fn a_tail_cut_mid_character_starts_with_the_replacement_character() {
    let payload = "é€".as_bytes().to_vec();

    let (forwarded, captured) = capture_with_limit([ReadStep::Bytes(payload.clone())], 4);

    assert_eq!(forwarded, payload, "the writer must see the raw bytes");
    assert!(captured.truncated, "five bytes exceed a four-byte limit");
    let tail = payload
        .get(1..)
        .expect("the retained tail is inside the payload");
    assert_eq!(captured.text, String::from_utf8_lossy(tail));
    assert!(
        captured.text.starts_with('\u{FFFD}'),
        "a tail cut mid-character must start with U+FFFD: {:?}",
        captured.text
    );
}

/// A zero limit retains nothing and reports truncation when any byte arrived.
#[rstest]
fn zero_limit_retains_nothing_and_reports_truncation() {
    let payload = b"anything".to_vec();

    let (forwarded, captured) = capture_with_limit([ReadStep::Bytes(payload.clone())], 0);

    assert_eq!(forwarded, payload);
    assert!(captured.truncated);
    assert_eq!(captured.text, "");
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

    /// Under any finite limit the forwarded bytes are the whole chunk
    /// concatenation and the capture is exactly its trailing `limit` bytes.
    ///
    /// Non-uniform chunks crossing the limit boundary catch a buffer that
    /// discards a prefix's worth of a new chunk, discards the newest bytes
    /// instead of the oldest, or reports truncation for a stream that fits.
    #[test]
    fn bounded_capture_retains_exactly_the_trailing_bytes(
        chunks in prop::collection::vec(
            prop::collection::vec(any::<char>(), 0..=12_000)
                .prop_map(|chars| chars.into_iter().collect::<String>()),
            0..=6,
        ),
        limit in 0usize..=64,
    ) {
        let expected = chunks.concat();
        let expected_bytes = expected.as_bytes();
        let tail_start = expected_bytes.len().saturating_sub(limit);
        let expected_tail = String::from_utf8_lossy(
            expected_bytes
                .get(tail_start..)
                .unwrap_or(expected_bytes),
        )
        .into_owned();
        let (forwarded, captured) = capture_with_limit(
            chunks
                .into_iter()
                .map(|chunk| ReadStep::Bytes(chunk.into_bytes())),
            limit,
        );

        prop_assert_eq!(forwarded, expected_bytes);
        prop_assert_eq!(captured.text, expected_tail);
        prop_assert_eq!(captured.truncated, expected_bytes.len() > limit);
    }
}
