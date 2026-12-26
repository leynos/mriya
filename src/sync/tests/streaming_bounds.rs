//! Tests for the bounded capture limits of the streaming runners.
//!
//! Each case drives a real child that writes more than the configured limit,
//! so the child would block on a full pipe if the forwarders stopped draining
//! while retaining only the tail.

use std::{
    ffi::OsString,
    time::{Duration, Instant},
};

use rstest::rstest;

use super::super::*;

/// A real child that overruns the pipe capacity and the capture limit on both
/// streams still finishes, reports its exit status and sets both truncation
/// flags.
///
/// Each stream carries 200,000 bytes, far more than both the 64-byte limit and
/// the kernel pipe buffer, so the child would block on a full pipe if either
/// forwarder stopped draining while it retained only the tail.
#[rstest]
fn streaming_runner_bounds_both_streams_of_a_large_child() {
    const LIMIT: usize = 64;
    let script = concat!(
        "head -c 200000 /dev/zero | tr '\\0' 'a'; ",
        "head -c 200000 /dev/zero | tr '\\0' 'b' 1>&2; ",
        "exit 9"
    );
    let runner = StreamingCommandRunner::new(None).with_capture_limit(LIMIT);

    let output = runner
        .run("sh", &[OsString::from("-c"), OsString::from(script)])
        .expect("a large child should still finish");

    assert_eq!(output.code, Some(9), "the child's own status must survive");
    assert!(output.stdout_truncated, "stdout exceeded the limit");
    assert!(output.stderr_truncated, "stderr exceeded the limit");
    assert_eq!(output.stdout, "a".repeat(LIMIT));
    assert_eq!(output.stderr, "b".repeat(LIMIT));
}

/// A deadline runner retains the same bounded tails and flags for a child
/// that finishes inside its deadline.
#[rstest]
fn deadline_runner_bounds_both_streams_of_a_large_child() {
    const LIMIT: usize = 64;
    let script = concat!(
        "head -c 200000 /dev/zero | tr '\\0' 'a'; ",
        "head -c 200000 /dev/zero | tr '\\0' 'b' 1>&2; ",
        "exit 3"
    );
    let runner = DeadlineCommandRunner::new(Instant::now() + Duration::from_secs(30))
        .with_capture_limit(LIMIT);

    let output = runner
        .run("sh", &[OsString::from("-c"), OsString::from(script)])
        .expect("a large child inside the deadline should finish");

    assert_eq!(output.code, Some(3));
    assert!(output.stdout_truncated);
    assert!(output.stderr_truncated);
    assert_eq!(output.stdout, "a".repeat(LIMIT));
    assert_eq!(output.stderr, "b".repeat(LIMIT));
}
