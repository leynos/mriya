//! Tests for journal clearance and the in-flight marker transitions.

use std::{
    sync::{
        Arc,
        Mutex,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::Duration,
};

use rstest::rstest;

use super::{RecordingSink, scope};
use crate::ownership::{
    AllocationScope,
    ClearOutcome,
    LedgerPersistError,
    LedgerSink,
    LedgerSnapshot,
    PendingCreate,
    ResourceLedger,
};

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

    ledger
        .mark_outcome_unknown()
        .expect("the in-memory ledger persists");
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
        .mark_format_pending("vol-1")
        .expect_err("the failing sink rejects the marker");
    assert!(
        !ledger.has_format_pending(),
        "a failed mark must not leave the format marker set"
    );
    assert_eq!(
        ledger.format_pending_volume(),
        None,
        "a failed mark must not leave the volume identifier set"
    );
}

#[rstest]
fn a_failed_format_clear_restores_the_previous_marker(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());
    ledger
        .mark_format_pending("vol-1")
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
    assert_eq!(
        ledger.format_pending_volume(),
        Some(String::from("vol-1")),
        "a failed clear must leave the recorded volume in place"
    );
}

/// A successful mark stores the volume identifier in the persisted snapshot,
/// and a successful clear removes it from both memory and the snapshot.
#[rstest]
fn the_format_marker_round_trips_the_volume_through_the_snapshot(scope: AllocationScope) {
    let sink = Arc::new(RecordingSink::default());
    let ledger = ResourceLedger::with_sink(scope, sink.clone());

    ledger
        .mark_format_pending("vol-cache")
        .expect("the working sink accepts the marker");

    assert!(ledger.has_format_pending());
    assert_eq!(
        ledger.format_pending_volume(),
        Some(String::from("vol-cache"))
    );
    assert_eq!(
        sink.snapshots
            .lock()
            .expect("snapshots")
            .last()
            .and_then(|snapshot| snapshot.format_pending_volume.clone()),
        Some(String::from("vol-cache")),
        "the identifier must be persisted with the marker"
    );

    ledger
        .clear_format_pending()
        .expect("the working sink accepts the clear");

    assert!(!ledger.has_format_pending());
    assert_eq!(ledger.format_pending_volume(), None);
    assert_eq!(
        sink.snapshots
            .lock()
            .expect("snapshots")
            .last()
            .and_then(|snapshot| snapshot.format_pending_volume.clone()),
        None,
        "clearing the marker must clear the persisted identifier"
    );
}

/// A sink whose `clear` pauses until the test releases it.
#[derive(Debug)]
struct BlockingClearSink {
    entered: Sender<()>,
    release: Mutex<Receiver<()>>,
    clears: Mutex<u32>,
}

impl LedgerSink for BlockingClearSink {
    fn persist(&self, _snapshot: &LedgerSnapshot) -> Result<(), LedgerPersistError> { Ok(()) }

    fn clear(&self) -> Result<(), LedgerPersistError> {
        self.entered.send(()).expect("the test waits for clear");
        self.release
            .lock()
            .expect("release receiver")
            .recv()
            .expect("the test releases clear");
        *self.clears.lock().expect("clears") += 1;
        Ok(())
    }
}

/// A concurrent `mark_outcome_unknown` must not persist after a clear has
/// already inspected the flag; the clear holds the ledger lock until its sink
/// call finishes, so the mark observes the cleared journal.
#[rstest]
fn clear_journal_holds_the_lock_while_clearing_the_sink(scope: AllocationScope) {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let sink = Arc::new(BlockingClearSink {
        entered: entered_tx,
        release: Mutex::new(release_rx),
        clears: Mutex::new(0),
    });
    let ledger = ResourceLedger::with_sink(scope, sink.clone());

    let (cleared_tx, cleared_rx) = mpsc::channel();
    let clear_ledger = ledger.clone();
    let clear_thread = thread::spawn(move || {
        cleared_tx
            .send(clear_ledger.clear_journal())
            .expect("the test observes the clear");
    });
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("clear reaches the sink");

    let (marked_tx, marked_rx) = mpsc::channel();
    let mark_ledger = ledger.clone();
    let mark_thread = thread::spawn(move || {
        marked_tx
            .send(mark_ledger.mark_outcome_unknown())
            .expect("the test observes the mark");
    });
    assert!(
        marked_rx.recv_timeout(Duration::from_millis(100)).is_err(),
        "mark_outcome_unknown must wait for the in-progress clear"
    );

    release_tx.send(()).expect("the test releases clear");
    assert_eq!(
        cleared_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("clear completes"),
        Ok(ClearOutcome::Cleared)
    );
    marked_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("mark completes after clear")
        .expect("the sink accepts the mark");
    clear_thread.join().expect("clear thread joins");
    mark_thread.join().expect("mark thread joins");
    assert!(ledger.has_unknown_outcome());
    assert_eq!(*sink.clears.lock().expect("clears"), 1);
}
