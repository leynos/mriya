//! Unit tests for the collection report summary renderer.

use super::{CollectStatus, CollectionReport, PathReport, render_collection_summary};
use crate::collect::{FileEntry, VerificationResult, VerificationStatus};

#[test]
fn an_empty_report_renders_no_summary() {
    let report = CollectionReport {
        paths: Vec::new(),
        total_duration_nanos: 5,
    };

    assert_eq!(render_collection_summary(&report), "");
}

#[test]
fn a_collected_path_reports_its_verification_and_file_count() {
    let report = CollectionReport {
        paths: vec![PathReport {
            path: String::from("results"),
            status: CollectStatus::Collected,
            attempts: 1,
            last_error: None,
            verification: Some(VerificationResult {
                status: VerificationStatus::Verified,
                reason: None,
                differing: Vec::new(),
                missing: Vec::new(),
                unexpected: Vec::new(),
                files: vec![FileEntry {
                    path: String::from("results/a.bin"),
                    size_bytes: 3,
                    sha256: String::from("abc"),
                }],
            }),
            duration_nanos: 10,
        }],
        total_duration_nanos: 12,
    };

    let summary = render_collection_summary(&report);

    assert!(
        summary.contains(
            "collection: results: collected after 1 attempt(s), verification verified, 1 file(s)"
        ),
        "{summary}"
    );
    assert!(
        summary.contains("collection: total time 12 ns"),
        "{summary}"
    );
}

#[test]
fn a_failed_path_reports_its_reason_without_verification() {
    let report = CollectionReport {
        paths: vec![PathReport {
            path: String::from("results"),
            status: CollectStatus::Failed,
            attempts: 3,
            last_error: Some(String::from("rsync exited with status 23")),
            verification: None,
            duration_nanos: 10,
        }],
        total_duration_nanos: 12,
    };

    let summary = render_collection_summary(&report);

    assert!(
        summary.contains(concat!(
            "collection: results: failed after 3 attempt(s), not verified, 0 file(s) ",
            "(rsync exited with status 23)"
        )),
        "{summary}"
    );
}

#[test]
fn an_unverified_path_reports_the_unavailable_verification() {
    let report = CollectionReport {
        paths: vec![PathReport {
            path: String::from("results"),
            status: CollectStatus::Unverified,
            attempts: 1,
            last_error: Some(String::from("verification unavailable: no digest")),
            verification: Some(VerificationResult::unavailable(
                "verification unavailable: no digest",
                Vec::new(),
            )),
            duration_nanos: 10,
        }],
        total_duration_nanos: 12,
    };

    let summary = render_collection_summary(&report);

    assert!(
        summary.contains(concat!(
            "collection: results: unverified after 1 attempt(s), verification unavailable, ",
            "0 file(s) (verification unavailable: no digest)"
        )),
        "{summary}"
    );
}
