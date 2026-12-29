//! Unit tests for composing outcomes around a recorded cleanup outcome.
//!
//! The provisioned scope runs cleanup exactly once, so these tests pass the
//! outcome it recorded rather than driving a backend themselves. The cleanup
//! invocation itself is covered by the orchestrator's behavioural scenarios.

use std::sync::Arc;

mod cancellation;
mod journal;

use super::*;
use crate::{
    cleanup::{CleanupFailure, CleanupReport},
    ownership::ResourceRef,
    sync::RemoteCommandOutput,
};

/// Provider failure used to name the generic parameter.
#[derive(Debug, thiserror::Error)]
#[error("fake backend failure")]
pub(super) struct FakeError;

/// The residue the fake reports when cleanup fails.
pub(super) fn cleanup_failure() -> CleanupFailure {
    let mut failure = CleanupFailure::new();
    failure.add(ResourceRef::server("srv-1", "zone"), "denied");
    failure
}

pub(super) fn ledger() -> ResourceLedger {
    ResourceLedger::in_memory(crate::ownership::AllocationScope::new("zone", "project"))
}

/// A completed run for composition tests.
pub(super) fn observed() -> ObservedRun {
    ObservedRun {
        output: RemoteCommandOutput {
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        },
        pre_stdout: None,
        post_stdout: None,
    }
}

#[test]
fn a_failure_with_verified_cleanup_keeps_the_primary_error() {
    let ledger = ledger();
    let cancellation = Cancellation::never();

    let error: RunError<FakeError> = finish_failure(
        &ledger,
        RunFailureInputs {
            primary: RunError::provision(FakeError),
            warnings: Vec::new(),
        },
        &cancellation,
        CleanupOutcome::Completed(CleanupReport::default()),
    );

    assert!(matches!(error, RunError::Provision { .. }), "{error:?}");
}

#[test]
fn a_failure_with_residue_reports_the_cleanup_failure() {
    let ledger = ledger();
    let cancellation = Cancellation::never();

    let error: RunError<FakeError> = finish_failure(
        &ledger,
        RunFailureInputs {
            primary: RunError::provision(FakeError),
            warnings: vec![RunWarning::Other(String::from("cache release failed"))],
        },
        &cancellation,
        CleanupOutcome::Failed(cleanup_failure()),
    );

    let RunError::Cleanup { failure } = error else {
        panic!("expected a cleanup failure, got {error:?}");
    };
    let rendered = failure.to_string();
    assert!(rendered.contains("srv-1"), "{rendered}");
    assert!(rendered.contains("cache release failed"), "{rendered}");
    assert!(
        rendered.contains("after: failed to create instance"),
        "{rendered}"
    );
}

#[test]
fn a_failure_with_interrupted_cleanup_reports_the_interruption() {
    let ledger = ledger();
    let cancellation = Cancellation::never();

    let error: RunError<FakeError> = finish_failure(
        &ledger,
        RunFailureInputs {
            primary: RunError::provision(FakeError),
            warnings: Vec::new(),
        },
        &cancellation,
        CleanupOutcome::Interrupted,
    );

    let RunError::Cleanup { failure } = error else {
        panic!("expected a cleanup failure, got {error:?}");
    };
    assert!(
        failure.interrupted,
        "the outcome must be marked interrupted"
    );
    assert!(failure.to_string().contains("second signal"), "{failure}");
}

/// Preserved resources from a verified cleanup are reported as warnings.
#[test]
fn preserved_resources_in_a_cleanup_report_are_reported_as_warnings() {
    let ledger = ledger();
    let cancellation = Cancellation::never();
    let report = CleanupReport {
        preserved: vec![ResourceRef::instance_volume("vol-1", "zone")],
        ..CleanupReport::default()
    };

    let (_observed, warnings) = finish_success::<FakeError>(
        &ledger,
        RunCompletion {
            observed: observed(),
            warnings: Vec::new(),
        },
        &cancellation,
        CleanupOutcome::Completed(report),
    )
    .expect("verified cleanup succeeds");

    assert!(
        warnings
            .iter()
            .any(|warning| matches!(warning, RunWarning::Preserved { resource } if resource.id() == "vol-1")),
        "{warnings:?}"
    );
}

/// An unknown outcome keeps the journal even when the clear race would have
/// succeeded, and reports the outcome rather than claiming removal.
#[test]
fn clear_journal_keeps_a_journal_when_the_outcome_is_unknown() {
    let sandbox = tempfile::TempDir::new().expect("the sandbox should be created");
    let root = camino::Utf8PathBuf::from_path_buf(sandbox.path().to_path_buf())
        .expect("the sandbox path should be UTF-8");
    let store = crate::recovery::JournalStore::at_root(root);
    let tag = crate::ownership::AllocationTag::generate();
    let journal = store
        .handle(&tag, &crate::recovery::AmbientIdentity)
        .expect("the identity is readable");
    let ledger = ResourceLedger::with_tag(
        crate::ownership::AllocationScope::new("zone", "project"),
        tag,
        Some(Arc::new(journal.clone())),
    );
    ledger
        .persist_initial()
        .expect("the initial journal write should succeed");
    ledger
        .mark_outcome_unknown()
        .expect("the journal records the unknown outcome");
    let mut warnings = Vec::new();

    let kept = clear_journal(&ledger, &mut warnings);

    assert!(kept.is_some(), "{kept:?}");
    assert!(journal.path().exists());
    assert!(
        warnings.iter().any(|warning| matches!(
            warning,
            RunWarning::UnknownOutcome {
                journal: Some(_),
                ..
            }
        )),
        "{warnings:?}"
    );
}
