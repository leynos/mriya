//! Tests for withholding only the exact completion record from stderr display.

use super::{CompletionFilter, StreamBytes, StreamEnd};

/// Consumes `chunks` in order and returns everything the filter would display.
fn displayed(nonce: &str, chunks: &[&[u8]]) -> Vec<u8> {
    let mut filter = CompletionFilter::new(nonce);
    let mut visible = Vec::new();
    for chunk in chunks {
        visible.extend(filter.consume(StreamBytes::new(chunk), StreamEnd::Open));
    }
    visible.extend(filter.consume(StreamBytes::new(&[]), StreamEnd::Eof));
    visible
}

#[test]
fn a_matching_record_is_withheld_and_workload_output_survives() {
    let input = b"progress\n\n__MRIYA_COMPLETION__:nonce-1:7\nlast\n";

    let visible = displayed("nonce-1", &[input]);

    assert_eq!(visible, b"progress\nlast\n");
}

#[test]
fn a_record_split_across_chunks_is_still_withheld_without_losing_output() {
    let chunks: &[&[u8]] = &[
        b"before\n",
        b"\n__MRIYA_COMPLETION__:",
        b"nonce-1:7\n",
        b"after\n",
    ];

    let visible = displayed("nonce-1", chunks);

    assert_eq!(visible, b"before\nafter\n");
}

#[test]
fn malformed_out_of_range_and_foreign_records_remain_visible() {
    let malformed = b"work\n\n__MRIYA_COMPLETION__:nonce-1:not-a-status\n";
    assert_eq!(displayed("nonce-1", &[malformed]), malformed);

    let out_of_range = b"work\n\n__MRIYA_COMPLETION__:nonce-1:256\n";
    assert_eq!(displayed("nonce-1", &[out_of_range]), out_of_range);

    let foreign = b"work\n\n__MRIYA_COMPLETION__:other:0\n";
    assert_eq!(displayed("nonce-1", &[foreign]), foreign);
}

#[test]
fn a_truncated_matching_record_is_withheld_not_displayed() {
    let chunks: &[&[u8]] = &[b"progress\n\n__MRIYA_COMPLETION__:nonce-1:7"];

    let visible = displayed("nonce-1", chunks);

    assert_eq!(visible, b"progress\n");
}

#[test]
fn a_malformed_candidate_followed_by_a_valid_record_still_withholds_the_valid_record() {
    let input = b"work\n\n__MRIYA_COMPLETION__:nonce-1:bad";
    let appended = b"\n__MRIYA_COMPLETION__:nonce-1:0\n";

    let visible = displayed("nonce-1", &[input, appended]);

    assert_eq!(visible, b"work\n\n__MRIYA_COMPLETION__:nonce-1:bad\n");
}
