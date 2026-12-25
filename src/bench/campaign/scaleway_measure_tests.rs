//! Unit tests for the pre-probe capture check.
//!
//! The probe parser requires every expected `key=value` line. A capture that
//! hit the streaming limit is a tail rather than a probe report, so the
//! measurement must fail with a capture-limit reason instead of letting the
//! parser report a misleading missing key.

use rstest::rstest;

use super::probe_stdout_for_measurement;

/// A complete probe capture is handed to the measurement unchanged.
#[test]
fn a_complete_probe_capture_is_accepted() {
    let report = String::from("arch=x86_64\ncpu=1\n");

    assert_eq!(
        probe_stdout_for_measurement(Some(report.clone()), false)
            .expect("a complete capture should be accepted"),
        report
    );
}

/// A truncated probe capture is rejected with a capture-limit reason.
#[rstest]
#[case::empty_tail("")]
#[case::partial_tail("cpu=1\nmem=1024\n")]
fn a_truncated_probe_capture_is_rejected(#[case] tail: &str) {
    let failure = probe_stdout_for_measurement(Some(String::from(tail)), true)
        .expect_err("a truncated capture must not be measured");

    assert!(
        failure.reason.contains("capture limit")
            && failure.reason.contains("truncated")
            && failure.reason.contains("pre-workload probe"),
        "the failure must name the truncated probe: {}",
        failure.reason
    );
    assert_eq!(failure.resource_ids, Vec::<String>::new());
    assert!(!failure.allocation_uncertain);
}

/// A probe that produced no output is rejected separately from truncation.
#[test]
fn a_missing_probe_output_is_rejected() {
    let failure = probe_stdout_for_measurement(None, false)
        .expect_err("a missing probe capture must not be measured");

    assert_eq!(failure.reason, "the pre-workload probe produced no output");
}
