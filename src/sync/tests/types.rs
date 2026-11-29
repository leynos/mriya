//! Tests for the command-output helpers and forwarder joins.

use std::{
    io::{self, Read},
    thread,
};

use super::super::{
    CommandOutput,
    SyncError,
    types::{forward_stream, join_forwarder},
};

#[test]
fn is_success_accepts_only_a_zero_status() {
    let success = CommandOutput {
        code: Some(0),
        stdout: String::new(),
        stderr: String::new(),
    };
    let failure = CommandOutput {
        code: Some(1),
        stdout: String::new(),
        stderr: String::new(),
    };
    let signalled = CommandOutput {
        code: None,
        stdout: String::new(),
        stderr: String::new(),
    };

    assert!(success.is_success());
    assert!(!failure.is_success());
    assert!(!signalled.is_success());
}

#[test]
fn joining_an_absent_forwarder_yields_no_output() {
    let output = join_forwarder(None, "prog", "stdout").expect("no forwarder cannot fail");
    assert_eq!(output, "");
}

#[test]
fn a_forwarder_failure_is_returned() {
    let handle = thread::spawn(|| {
        Err(SyncError::Spawn {
            program: String::from("prog"),
            message: String::from("stream failed"),
        })
    });

    let error = join_forwarder(Some(handle), "prog", "stdout")
        .expect_err("a failed forwarder must surface");
    assert!(error.to_string().contains("stream failed"), "{error}");
}

#[test]
fn a_panicking_forwarder_is_reported() {
    let handle = thread::spawn(|| -> Result<String, SyncError> { panic!("forwarder panic") });

    let error = join_forwarder(Some(handle), "prog", "stderr")
        .expect_err("a panicking forwarder must surface");
    assert!(error.to_string().contains("panicked"), "{error}");
}

/// A reader that fails on its first read.
struct FailingReader;

impl Read for FailingReader {
    fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("read failed"))
    }
}

#[test]
fn a_stream_read_failure_is_reported() {
    let handle = forward_stream(FailingReader, false, "prog");

    let result = handle.join().expect("the forwarder must not panic");
    let error = result.expect_err("a read failure must surface");
    assert!(error.to_string().contains("read failed"), "{error}");
}
