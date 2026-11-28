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
};

use proptest::prelude::*;
use rstest::rstest;

use super::forward_stream;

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

/// A zero-byte read is end of file, and the forwarder must stop there.
///
/// The second read fails, so a forwarder that treats `0` as "keep reading"
/// cannot spin: it returns the scripted failure as
/// [`SyncError::Spawn`](crate::sync::SyncError::Spawn), and this assertion
/// fails promptly instead of the suite hanging at the join.
#[rstest]
fn zero_byte_read_ends_the_forwarder() {
    let reader = ScriptedReader::new([
        ReadStep::EndOfFile,
        ReadStep::Failed("read after end of file"),
    ]);

    let captured = forward_stream(reader, false, "scripted-reader")
        .join()
        .expect("forwarder thread should not panic");

    assert_eq!(captured, Ok(String::new()));
}

/// A payload is captured in full, and the end of file that follows ends it.
///
/// A forwarder that breaks on a non-zero read instead of a zero one returns an
/// empty capture before it writes anything, so the equality fails without
/// waiting for the scripted error that follows end of file.
#[rstest]
fn payload_is_captured_before_end_of_file() {
    let payload = b"forwarded output".to_vec();
    let reader = ScriptedReader::new([
        ReadStep::Bytes(payload.clone()),
        ReadStep::EndOfFile,
        ReadStep::Failed("read after end of file"),
    ]);

    let captured = forward_stream(reader, false, "scripted-reader")
        .join()
        .expect("forwarder thread should not panic");

    assert_eq!(captured, Ok(String::from_utf8_lossy(&payload).into_owned()));
}

/// A chunk larger than the forwarder's buffer is captured without loss.
///
/// The forwarder reads through an 8 KiB `BufReader`, so a 9,000-byte chunk
/// spans two reads and exercises the reader's remainder handling.
#[rstest]
fn payload_larger_than_the_read_buffer_is_captured() {
    let payload = vec![b'x'; 9_000];
    let reader = ScriptedReader::new([
        ReadStep::Bytes(payload.clone()),
        ReadStep::EndOfFile,
        ReadStep::Failed("read after end of file"),
    ]);

    let captured = forward_stream(reader, false, "scripted-reader")
        .join()
        .expect("forwarder thread should not panic");

    assert_eq!(captured, Ok(String::from_utf8_lossy(&payload).into_owned()));
}

/// An empty chunk is skipped rather than mistaken for end of file.
#[rstest]
fn empty_chunks_do_not_end_the_stream() {
    let reader = ScriptedReader::new([
        ReadStep::Bytes(Vec::new()),
        ReadStep::Bytes(b"after-empty".to_vec()),
        ReadStep::EndOfFile,
        ReadStep::Failed("read after end of file"),
    ]);

    let captured = forward_stream(reader, false, "scripted-reader")
        .join()
        .expect("forwarder thread should not panic");

    assert_eq!(captured, Ok(String::from("after-empty")));
}

proptest! {
    /// The capture is the whole stream, however the stream is chunked.
    ///
    /// The generated chunks include empty payloads and chunks larger than the
    /// forwarder's buffer, so each case also exercises the reader's remainder
    /// handling. The scripted error after end of file keeps a wrong comparison
    /// from spinning.
    #[test]
    fn capture_is_the_concatenation_of_chunks(
        chunks in prop::collection::vec(
            prop::collection::vec(any::<u8>(), 0..=12_000),
            0..=6,
        ),
    ) {
        let expected = chunks.concat();
        let reader = ScriptedReader::new(
            chunks
                .into_iter()
                .map(ReadStep::Bytes)
                .chain([
                    ReadStep::EndOfFile,
                    ReadStep::Failed("read after end of file"),
                ]),
        );

        let captured = forward_stream(reader, false, "scripted-reader")
            .join()
            .expect("forwarder thread should not panic");

        prop_assert_eq!(
            captured,
            Ok(String::from_utf8_lossy(&expected).into_owned())
        );
    }
}
