//! Journal retention and removal around a composed cleanup outcome.
//!
//! The warning text alone cannot distinguish an in-memory ledger from a
//! journal-backed one, so these cases use real journals where the difference
//! matters.

use std::sync::Arc;

use camino::Utf8PathBuf;

use super::{super::*, FakeError, ledger, observed};

/// Sink whose journal writes succeed but whose removal fails.
#[derive(Debug)]
struct UnclearableSink;

impl crate::ownership::LedgerSink for UnclearableSink {
    fn persist(
        &self,
        _snapshot: &crate::ownership::LedgerSnapshot,
    ) -> Result<(), crate::ownership::LedgerPersistError> {
        Ok(())
    }

    fn location(&self) -> Option<crate::ownership::JournalRef> {
        crate::ownership::JournalRef::parse("/tmp/journal.json")
    }

    fn clear(&self) -> Result<(), crate::ownership::LedgerPersistError> {
        Err(crate::ownership::LedgerPersistError::new("read-only"))
    }
}

#[test]
fn a_journal_that_cannot_be_removed_is_reported_as_a_warning() {
    let ledger = ResourceLedger::with_sink(
        crate::ownership::AllocationScope::new("zone", "project"),
        Arc::new(UnclearableSink),
    );
    let cancellation = Cancellation::never();

    let (_observed, warnings) = finish_success::<FakeError>(
        &ledger,
        RunCompletion {
            observed: observed(),
            warnings: Vec::new(),
        },
        &cancellation,
        CleanupOutcome::Completed(CleanupReport::default()),
    )
    .expect("verified cleanup succeeds");

    assert!(
        warnings.iter().any(|warning| matches!(
            warning,
            RunWarning::JournalRemovalFailed { message } if message.contains("read-only")
        )),
        "{warnings:?}"
    );
}

/// An unknown outcome on an in-memory ledger must not promise a replay.
///
/// There is no journal for `mriya recover` to find, so the warning names the
/// allocation tag instead of sending the operator to a command that cannot
/// help.
#[test]
fn an_in_memory_unknown_outcome_says_no_journal_exists() {
    let ledger = ledger();
    ledger
        .mark_outcome_unknown()
        .expect("the in-memory ledger persists");
    let cancellation = Cancellation::never();

    let error: RunError<FakeError> = finish_failure(
        &ledger,
        RunFailureInputs {
            primary: RunError::Provision(FakeError),
            warnings: Vec::new(),
        },
        &cancellation,
        CleanupOutcome::Completed(CleanupReport::default()),
    );

    let RunError::Cleanup { failure } = error else {
        panic!("expected a cleanup failure, got {error:?}");
    };
    assert!(
        failure.warnings.iter().any(|warning| matches!(
            warning,
            RunWarning::UnknownOutcome {
                tag,
                journal: None,
            } if tag == ledger.tag().as_str()
        )),
        "the unknown outcome must name the allocation tag without a journal: {:?}",
        failure.warnings
    );
}

/// A journal-backed unknown outcome keeps the journal and names its path.
#[test]
fn a_journal_backed_unknown_outcome_keeps_the_journal_and_says_where() {
    let sandbox = tempfile::TempDir::new().expect("the sandbox should be created");
    let root = Utf8PathBuf::from_path_buf(sandbox.path().to_path_buf())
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
    let cancellation = Cancellation::never();

    let error: RunError<FakeError> = finish_failure(
        &ledger,
        RunFailureInputs {
            primary: RunError::Provision(FakeError),
            warnings: Vec::new(),
        },
        &cancellation,
        CleanupOutcome::Completed(CleanupReport::default()),
    );

    let RunError::Cleanup { failure } = error else {
        panic!("expected a cleanup failure, got {error:?}");
    };
    assert!(
        failure.warnings.iter().any(|warning| matches!(
            warning,
            RunWarning::UnknownOutcome {
                journal: Some(reference),
                ..
            } if reference.as_str() == journal.path().as_str()
        )),
        "the kept journal must be named: {:?}",
        failure.warnings
    );
    assert!(
        journal.path().exists(),
        "the journal must survive an unknown outcome: {}",
        journal.path()
    );
}
