//! Unit tests for the protocol-line filter's chunk and prefix handling.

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
