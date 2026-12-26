//! Unit tests for the protocol-line filter's chunk and prefix handling.

use proptest::prelude::*;

use super::ProtocolLineFilter;

/// Collects the forwarded bytes after filtering `chunks`.
fn forwarded(chunks: &[&[u8]]) -> String {
    let mut filter = ProtocolLineFilter::new("MRIYA_CACHE_GUARD=started:abc");
    let mut out = Vec::new();
    for chunk in chunks {
        out.extend(filter.forward(chunk));
    }
    out.extend(filter.finish());
    String::from_utf8(out).expect("forwarded bytes should be UTF-8")
}

/// A marker split across chunks is hidden, while a later identical line
/// from the workload survives.
#[test]
fn a_split_marker_is_hidden_and_a_later_copy_survives() {
    assert_eq!(
        forwarded(&[
            b"warning\n\nMRIYA_CACHE",
            b"_GUARD=started:abc\nworkload\nMRIYA_CACHE_GUARD=started:abc\n",
        ]),
        "warning\nworkload\nMRIYA_CACHE_GUARD=started:abc\n"
    );
}

/// A line that starts like the marker but differs is not hidden.
#[test]
fn a_non_matching_prefix_is_forwarded() {
    assert_eq!(
        forwarded(&[b"MRIYA_CACHE_GUARD=started:not-the-token\n"]),
        "MRIYA_CACHE_GUARD=started:not-the-token\n"
    );
}

/// An empty workload stderr leaves nothing after the framed marker is
/// hidden.
#[test]
fn an_empty_stream_produces_empty_stderr() {
    assert_eq!(forwarded(&[b"\nMRIYA_CACHE_GUARD=started:abc\n"]), "");
}

/// Startup output ending in a newline keeps that newline and the workload
/// output that follows the framed marker.
#[test]
fn a_terminated_startup_line_keeps_its_boundary() {
    assert_eq!(
        forwarded(&[b"notice\n\nMRIYA_CACHE_GUARD=started:abc\nworkload\n"]),
        "notice\nworkload\n"
    );
}

/// Startup output without a trailing newline is not given one when the
/// framing newline is removed with the marker.
#[test]
fn an_unterminated_startup_line_keeps_its_boundary() {
    assert_eq!(
        forwarded(&[b"notice\nMRIYA_CACHE_GUARD=started:abc\nworkload\n"]),
        "noticeworkload\n"
    );
}

/// The held framing newline survives a chunk boundary until the marker
/// decides whether it belongs to the protocol record.
#[test]
fn a_framing_newline_split_across_chunks_is_dropped_with_the_marker() {
    assert_eq!(
        forwarded(&[
            b"notice",
            b"\n",
            b"MRIYA_CACHE",
            b"_GUARD=started:abc\nworkload\n",
        ]),
        "noticeworkload\n"
    );
}

/// Forwards raw bytes and returns them without UTF-8 decoding.
fn forwarded_bytes(chunks: &[&[u8]], marker: &str) -> Vec<u8> {
    let mut filter = ProtocolLineFilter::new(marker);
    let mut out = Vec::new();
    for chunk in chunks {
        out.extend(filter.forward(chunk));
    }
    out.extend(filter.finish());
    out
}

proptest! {
    /// Chunk boundaries never change the forwarded bytes for arbitrary input,
    /// including bytes that split the needle or its framing newline.
    #[test]
    fn chunking_does_not_change_forwarded_bytes(
        input in prop::collection::vec(any::<u8>(), 0..512),
        chunk_size in 1_usize..=17,
    ) {
        let marker = "MRIYA_CACHE_GUARD=started:abc";
        let whole = forwarded_bytes(&[&input], marker);
        let chunks: Vec<&[u8]> = input.chunks(chunk_size).collect();
        let split = forwarded_bytes(&chunks, marker);
        prop_assert_eq!(split, whole);
    }

    /// The first framed marker is hidden for any chunking, while a later
    /// identical line is treated as workload output.
    #[test]
    fn the_first_marker_is_hidden_under_any_chunking(
        startup in "[a-zA-Z0-9 ]{0,24}",
        tail in prop::collection::vec(
            prop_oneof![
                Just("MRIYA_CACHE_GUARD=started:abc\n".to_owned()),
                prop::string::string_regex("[a-zA-Z0-9 \n]{0,12}")
                    .expect("valid tail regex"),
            ],
            0..4,
        ),
        chunk_size in 1_usize..=11,
    ) {
        const MARKER: &str = "MRIYA_CACHE_GUARD=started:abc";
        let tail = tail.concat();
        let input = format!("{startup}\n{MARKER}\n{tail}");
        let expected = format!("{startup}{tail}");
        let chunks: Vec<&[u8]> = input.as_bytes().chunks(chunk_size).collect();
        let output = forwarded_bytes(&chunks, MARKER);
        prop_assert_eq!(String::from_utf8(output).expect("input was UTF-8"), expected);
    }
}
