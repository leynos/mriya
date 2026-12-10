//! Tests for journal clearance and the in-flight marker transitions.

use std::sync::Arc;

use rstest::rstest;

use super::{RecordingSink, scope};
use crate::ownership::{AllocationScope, ClearOutcome, PendingCreate, ResourceLedger};

#[rstest]
fn clearing_the_journal_reports_whether_the_file_was_removed(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());

    assert_eq!(
        ledger.clear_journal(),
        Ok(ClearOutcome::Cleared),
        "a settled journal is removed"
    );
    assert_eq!(
        *sink.clears.lock().expect("clears"),
        1,
        "the sink was cleared"
    );

    ledger.mark_outcome_unknown();
    assert_eq!(
        ledger.clear_journal(),
        Ok(ClearOutcome::KeptUnknownOutcome),
        "an unknown outcome keeps the journal"
    );
    assert_eq!(
        *sink.clears.lock().expect("clears"),
        1,
        "a kept journal is not cleared"
    );
    assert!(
        ledger.journal_path().is_some(),
        "a kept journal still reports its path"
    );
    assert!(ledger.has_unknown_outcome());

    ledger.resolve_outcome().expect("the in-memory flag clears");
    assert!(!ledger.has_unknown_outcome());
}

#[rstest]
fn a_failed_pending_create_mark_restores_the_previous_marker(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    ledger
        .mark_pending_create(PendingCreate::Server)
        .expect("the working sink accepts the marker");
    assert_eq!(ledger.pending_create(), Some(PendingCreate::Server));

    *sink.fail.lock().expect("fail flag") = true;
    ledger
        .mark_pending_create(PendingCreate::Volume)
        .expect_err("the failing sink rejects the marker");
    assert_eq!(
        ledger.pending_create(),
        Some(PendingCreate::Server),
        "a failed mark must leave the previous marker in place"
    );

    ledger
        .clear_pending_create()
        .expect_err("the failing sink rejects the clear");
    assert_eq!(
        ledger.pending_create(),
        Some(PendingCreate::Server),
        "a failed clear must leave the marker in place"
    );
}

#[rstest]
fn a_failed_format_mark_restores_the_previous_marker(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    *sink.fail.lock().expect("fail flag") = true;
    ledger
        .mark_format_pending()
        .expect_err("the failing sink rejects the marker");
    assert!(
        !ledger.has_format_pending(),
        "a failed mark must not leave the format marker set"
    );
}

#[rstest]
fn a_failed_format_clear_restores_the_previous_marker(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    ledger
        .mark_format_pending()
        .expect("the working sink accepts the marker");
    assert!(ledger.has_format_pending());
    *sink.fail.lock().expect("fail flag") = true;
    ledger
        .clear_format_pending()
        .expect_err("the failing sink rejects the clear");
    assert!(
        ledger.has_format_pending(),
        "a failed clear must leave the format marker set"
    );
}
