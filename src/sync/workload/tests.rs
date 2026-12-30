//! Pure tests for completion-record parsing and verification.

use super::{
    super::completion::{COMPLETION_RECORD_PREFIX, extract_completion_nonce},
    *,
};

/// Builds a raw SSH output with the supplied status and stderr.
fn raw(code: Option<i32>, stderr: &str) -> RemoteCommandOutput {
    RemoteCommandOutput {
        exit_code: code,
        stdout: String::from("workload stdout\n"),
        stderr: stderr.to_owned(),
    }
}

/// A matching record yields the workload's status and is removed from
/// stderr while other workload output survives.
#[test]
fn a_matching_record_is_consumed_and_preserves_other_output() {
    let stderr = format!("progress\n\n{COMPLETION_RECORD_PREFIX}nonce-1:7\nlast line\n");

    let verified =
        verify_completion(raw(Some(0), &stderr), "nonce-1").expect("record should verify");

    assert_eq!(verified.exit_code, Some(7));
    assert_eq!(verified.stdout, "workload stdout\n");
    assert_eq!(verified.stderr, "progress\nlast line\n");
}

/// Workload stderr without a trailing newline is preserved exactly when
/// the wrapper's synthetic separator and record are removed.
#[test]
fn a_record_preserves_stderr_without_a_trailing_newline() {
    let stderr = format!("progress\n{COMPLETION_RECORD_PREFIX}nonce-1:7\n");

    let verified =
        verify_completion(raw(Some(0), &stderr), "nonce-1").expect("record should verify");

    assert_eq!(verified.exit_code, Some(7));
    assert_eq!(verified.stderr, "progress");
}

/// Empty workload stderr leaves no bytes behind after verification.
#[test]
fn a_record_without_workload_stderr_cleans_completely() {
    let stderr = format!("\n{COMPLETION_RECORD_PREFIX}nonce-1:0\n");

    let verified =
        verify_completion(raw(Some(0), &stderr), "nonce-1").expect("record should verify");

    assert_eq!(verified.exit_code, Some(0));
    assert_eq!(verified.stderr, "");
}

/// A workload exit of 255 is verified when the record says 255 and SSH
/// itself returned zero.
#[test]
fn a_workload_exit_of_255_is_verified_from_the_record() {
    let stderr = format!("\n{COMPLETION_RECORD_PREFIX}nonce-1:255\n");

    let verified =
        verify_completion(raw(Some(0), &stderr), "nonce-1").expect("record should verify");

    assert_eq!(verified.exit_code, Some(255));
    assert_eq!(verified.stderr, "");
}

/// SSH status 255 is a transport failure even when a record is present.
#[test]
fn ssh_status_255_is_a_transport_failure() {
    let stderr = format!("\n{COMPLETION_RECORD_PREFIX}nonce-1:0\n");

    let error = verify_completion(raw(Some(255), &stderr), "nonce-1")
        .expect_err("SSH 255 must not be a verified status");

    assert!(
        matches!(error, SyncError::Transport { ref message } if message.contains("status 255")),
        "{error:?}"
    );
}

/// A missing record, a duplicate record, and a malformed status are
/// protocol failures.
#[test]
fn missing_duplicate_and_malformed_records_fail() {
    let missing = verify_completion(raw(Some(0), "workload output\n"), "nonce-1")
        .expect_err("missing record");
    assert!(
        matches!(missing, SyncError::Transport { ref message } if message.contains("missing")),
        "{missing:?}"
    );

    let duplicate =
        format!("\n{COMPLETION_RECORD_PREFIX}nonce-1:0\n\n{COMPLETION_RECORD_PREFIX}nonce-1:0\n");
    let duplicate_error =
        verify_completion(raw(Some(0), &duplicate), "nonce-1").expect_err("duplicate record");
    assert!(
        matches!(duplicate_error, SyncError::Transport { ref message } if message.contains("more than one")),
        "{duplicate_error:?}"
    );

    let malformed = format!("\n{COMPLETION_RECORD_PREFIX}nonce-1:not-a-status\n");
    let malformed_error =
        verify_completion(raw(Some(0), &malformed), "nonce-1").expect_err("malformed record");
    assert!(
        matches!(malformed_error, SyncError::Transport { ref message } if message.contains("invalid status")),
        "{malformed_error:?}"
    );
}

/// A record for another invocation is kept as workload output.
#[test]
fn a_record_for_another_invocation_is_treated_as_workload_output() {
    let stderr = format!(
        "problem\n{COMPLETION_RECORD_PREFIX}other:9\n\n{COMPLETION_RECORD_PREFIX}nonce-1:0\n"
    );

    let verified =
        verify_completion(raw(Some(0), &stderr), "nonce-1").expect("record should verify");

    assert_eq!(
        verified.stderr,
        format!("problem\n{COMPLETION_RECORD_PREFIX}other:9\n")
    );
}

/// The wrapper keeps the workload text shell-escaped, carries the nonce,
/// and emits a record from the captured status.
#[test]
fn the_wrapper_escapes_the_workload_and_embeds_the_nonce() {
    let wrapped = wrap_workload("echo 'a b'", "nonce-1");

    assert!(wrapped.contains("__MRIYA_COMPLETION__"), "{wrapped}");
    assert!(wrapped.contains("nonce-1"), "{wrapped}");
    assert!(wrapped.contains("mriya_status=$?"), "{wrapped}");
    assert!(wrapped.contains("exit 0"), "{wrapped}");
    assert!(
        wrapped.contains("printf '\\n__MRIYA_COMPLETION__:%s:%s\\n'"),
        "{wrapped}"
    );
    assert_eq!(
        extract_completion_nonce(&wrapped).as_deref(),
        Some("nonce-1")
    );
}

/// Transport diagnostics withhold a matching completion record while keeping
/// workload stderr, so a lost result does not print the protocol control line.
#[test]
fn transport_diagnostics_remove_the_matching_record() {
    let stderr = format!("progress\n\n{COMPLETION_RECORD_PREFIX}nonce-1:7\n");
    for code in [Some(255), Some(1), None] {
        let error = verify_completion(raw(code, &stderr), "nonce-1")
            .expect_err("every transport path must stay a transport failure");

        let SyncError::Transport { message } = &error else {
            panic!("expected a transport failure, got {error:?}");
        };
        assert!(
            message.contains("progress"),
            "workload stderr must survive the diagnostic: {message}"
        );
        assert!(
            !message.contains(COMPLETION_RECORD_PREFIX),
            "the matching completion record must be withheld: {message}"
        );
    }
}

/// A mismatched completion record is workload output and stays visible in a
/// transport diagnostic, just as it stays in a verified workload's stderr.
#[test]
fn transport_diagnostics_keep_a_record_for_another_invocation() {
    let stderr = format!("{COMPLETION_RECORD_PREFIX}other:9\n");
    let error = verify_completion(raw(Some(255), &stderr), "nonce-1")
        .expect_err("status 255 must remain a transport failure");

    let SyncError::Transport { message } = &error else {
        panic!("expected a transport failure, got {error:?}");
    };
    assert!(
        message.contains(&format!("{COMPLETION_RECORD_PREFIX}other:9")),
        "another invocation's record is workload output: {message}"
    );
}

/// A matching record that reaches EOF without its newline is truncated and
/// must never be accepted as a verified status.
#[test]
fn a_truncated_matching_record_is_a_protocol_failure() {
    let stderr = format!("progress\n{COMPLETION_RECORD_PREFIX}nonce-1:7");

    let error = verify_completion(raw(Some(0), &stderr), "nonce-1")
        .expect_err("a truncated record must not verify");

    assert!(
        matches!(error, SyncError::Transport { ref message } if message.contains("truncated")),
        "{error:?}"
    );
}

/// A status above the shell's 0..=255 range is malformed, not a large exit
/// code, even when the wrapper that delivered it exited zero.
#[test]
fn an_out_of_range_status_is_a_protocol_failure() {
    let stderr = format!("\n{COMPLETION_RECORD_PREFIX}nonce-1:256\n");

    let error = verify_completion(raw(Some(0), &stderr), "nonce-1")
        .expect_err("status 256 must be rejected");

    assert!(
        matches!(error, SyncError::Transport { ref message } if message.contains("invalid status")),
        "{error:?}"
    );
}
