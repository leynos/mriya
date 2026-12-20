//! Scripted retention outcomes for the init success path.

use std::sync::Arc;

use camino::Utf8PathBuf;
use rstest::rstest;

use super::{
    CleanupMode,
    FakeBackend,
    FakeError,
    FakeWriter,
    ledger_with_owned_volume,
    orchestrator,
    request,
    volume,
};
use crate::{
    Cancellation,
    cancel::{CancelHandle, Signal},
    init::{InitError, InitOrchestrator, InitOutcome, finish::InitContext},
    ownership::{AllocationTag, Disposition, LedgerSink, ResourceKind, ResourceLedger},
    test_support::ScriptedRunner,
};

/// Journal sink that accepts the first snapshot and refuses every later one.
///
/// The seeded journal therefore exists on disk and keeps its real path, while
/// the retention promotion — a later write — can never be persisted. That is
/// the state the finding describes: a durable journal whose `Owned` volume
/// could not be promoted.
#[derive(Debug)]
struct UnpromotableJournal {
    /// The real journal that accepts the seeding write.
    inner: crate::recovery::RecoveryJournal,
    /// Whether the seeding write has been taken.
    seeded: std::sync::atomic::AtomicBool,
}

impl crate::ownership::LedgerSink for UnpromotableJournal {
    fn persist(
        &self,
        snapshot: &crate::ownership::LedgerSnapshot,
    ) -> Result<(), crate::ownership::LedgerPersistError> {
        // Only the first write succeeds. The ledger's `record_tolerant` seed
        // is that write; the retention promotion afterwards always fails.
        if !self.seeded.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return crate::ownership::LedgerSink::persist(&self.inner, snapshot);
        }
        Err(crate::ownership::LedgerPersistError::new("disk full"))
    }

    fn location(&self) -> Option<crate::ownership::JournalRef> {
        crate::ownership::LedgerSink::location(&self.inner)
    }

    fn clear(&self) -> Result<(), crate::ownership::LedgerPersistError> {
        // Removal is real, so the all-verified case can prove the journal is
        // cleared while the promotion-failure cases prove it is kept.
        crate::ownership::LedgerSink::clear(&self.inner)
    }
}

/// Builds a ledger whose journal exists on disk but cannot persist promotion.
fn ledger_with_unpromotable_journal() -> (tempfile::TempDir, ResourceLedger) {
    let temp = tempfile::TempDir::new().expect("a temporary directory must be created");
    let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .expect("the temporary path must be UTF-8")
        .join("mriya")
        .join("runs");
    let store = crate::recovery::JournalStore::at_root(root);
    let tag = AllocationTag::generate();
    let journal = store
        .handle(&tag, &crate::recovery::AmbientIdentity)
        .expect("the identity is readable");
    let sink = UnpromotableJournal {
        inner: journal,
        seeded: std::sync::atomic::AtomicBool::new(false),
    };
    let ledger = ResourceLedger::with_tag(
        crate::ownership::AllocationScope::new("fr-par-1", "project"),
        tag,
        Some(Arc::new(sink) as Arc<dyn LedgerSink>),
    );
    // The seed write succeeds, so the journal exists; only the later promotion
    // is refused.
    ledger.record_tolerant(
        crate::ownership::ResourceRef::instance_volume("vol-1", "fr-par-1"),
        crate::ownership::Disposition::Owned,
    );
    (temp, ledger)
}

/// One scripted retention outcome.
#[derive(Clone, Copy, Debug)]
enum RetentionCase {
    /// The volume is retained and its identifier is written to configuration.
    Success,
    /// Cleanup cannot verify its postconditions.
    FailedCleanup,
    /// The configuration write fails after retention is persisted.
    ConfigWriteFailure,
    /// Persisting the retained disposition fails.
    Unpersistable,
    /// Persisting retention fails and cleanup cannot verify its work.
    UnpersistableAndFailedCleanup,
    /// Persisting retention fails and a second signal stops cleanup.
    UnpersistableAndInterrupted,
    /// A signal arrives before the outcome is written.
    Signalled,
}

impl RetentionCase {
    /// The cleanup outcome the fake backend reports.
    fn cleanup_mode(self) -> CleanupMode {
        match self {
            Self::FailedCleanup | Self::UnpersistableAndFailedCleanup => CleanupMode::Failed,
            Self::UnpersistableAndInterrupted => CleanupMode::Pending,
            Self::Success | Self::ConfigWriteFailure | Self::Unpersistable | Self::Signalled => {
                CleanupMode::Completed
            }
        }
    }

    /// Whether the configuration writer rejects the write.
    fn writer_fails(self) -> bool { matches!(self, Self::ConfigWriteFailure) }

    /// Whether this case needs a journal that refuses the promotion.
    fn is_unpersistable(self) -> bool {
        matches!(
            self,
            Self::Unpersistable
                | Self::UnpersistableAndFailedCleanup
                | Self::UnpersistableAndInterrupted
        )
    }

    /// Whether helper cleanup is left unresolved on this case's path.
    fn helpers_unresolved(self) -> bool {
        matches!(
            self,
            Self::UnpersistableAndFailedCleanup | Self::UnpersistableAndInterrupted
        )
    }

    /// Builds the cancellation view, signalling it for the cases that need it.
    ///
    /// The interrupted case needs a live handle so the test can send its
    /// second signal; the signalled case only needs the first already in place.
    fn cancellation(self) -> (Option<CancelHandle>, Cancellation) {
        if matches!(self, Self::Signalled | Self::UnpersistableAndInterrupted) {
            let (handle, cancellation) = CancelHandle::channel(crate::sync::kill_active_children);
            handle.cancel(Signal::Interrupt);
            (Some(handle), cancellation)
        } else {
            (None, Cancellation::never())
        }
    }

    /// The number of configuration write attempts this case expects.
    fn expected_writes(self) -> usize {
        match self {
            Self::FailedCleanup
            | Self::Unpersistable
            | Self::UnpersistableAndFailedCleanup
            | Self::UnpersistableAndInterrupted => 0,
            Self::Success | Self::ConfigWriteFailure | Self::Signalled => 1,
        }
    }
}

/// The observed outcome of one retention run, with the fakes to assert on.
struct RetentionRun {
    /// The scripted case that was run.
    case: RetentionCase,
    /// Backend the orchestrator called for cleanup.
    backend: FakeBackend,
    /// Configuration writer the orchestrator called for the retained ID.
    writer: FakeWriter,
    /// Ledger the run used.
    ledger: ResourceLedger,
    /// Temporary directory holding the unpersistable journal, when one was used.
    journal_guard: Option<tempfile::TempDir>,
    /// What `finish_success` returned.
    result: Result<InitOutcome, InitError<FakeError>>,
}

impl RetentionRun {
    /// Runs one scripted retention case end to end.
    async fn start(case: RetentionCase) -> Self {
        let backend = FakeBackend::new(case.cleanup_mode());
        let observer = backend.clone();
        let writer = FakeWriter::new(case.writer_fails());
        let orchestrator = orchestrator(backend.clone(), writer.clone());
        let request = request();
        // The unpersistable cases need a journal that exists but refuses the
        // retention write, so the test can assert whether it survives.
        let (journal_guard, ledger) = if case.is_unpersistable() {
            let (guard, ledger) = ledger_with_unpromotable_journal();
            (Some(guard), ledger)
        } else {
            (None, ledger_with_owned_volume(None))
        };
        let (handle, cancellation) = case.cancellation();
        let context = InitContext {
            request: &request,
            ledger: &ledger,
            cancellation: &cancellation,
        };
        let result = run_finish(
            orchestrator,
            &context,
            FinishRun {
                case,
                handle,
                observer,
            },
        )
        .await;
        Self {
            case,
            backend,
            writer,
            ledger,
            journal_guard,
            result,
        }
    }

    /// Asserts the run's outcome, writes, cleanup call, and journal policy.
    fn assert_outcome(&self, expected_fragments: Option<&[&str]>) {
        match expected_fragments {
            Some(fragments) => self.assert_failure(fragments),
            None => self.assert_success(),
        }
        assert_eq!(self.writer.write_attempts(), self.case.expected_writes());
        assert_eq!(self.backend.cleanup_calls(), 1);
        self.assert_journal_policy();
    }

    /// Asserts the run reported a failure naming every expected fragment.
    fn assert_failure(&self, fragments: &[&str]) {
        let error = self
            .result
            .as_ref()
            .expect_err("this case must report a failure");
        let rendered = error.to_string();
        for fragment in fragments {
            assert!(
                rendered.contains(fragment),
                "`{fragment}` must appear in: {rendered}"
            );
        }
        assert_eq!(
            rendered.matches("vol-1 is retained").count(),
            1,
            "the retained note must appear exactly once: {rendered}"
        );
        if self.case.helpers_unresolved() {
            assert!(
                !rendered.contains("remove it before running"),
                "the only record of unresolved helpers must not be removed: {rendered}"
            );
            assert!(
                rendered.contains("preserves the formatted volume"),
                "the note must explain that recovery preserves the formatted volume: {rendered}"
            );
        }
    }

    /// Asserts the run succeeded and the ledger marks the volume retained.
    fn assert_success(&self) {
        let outcome = self.result.as_ref().expect("retention must succeed");
        assert_eq!(outcome.volume_id, "vol-1");
        assert_eq!(
            self.ledger
                .find(ResourceKind::InstanceVolume, "vol-1")
                .map(|entry| entry.disposition),
            Some(Disposition::Retained)
        );
    }

    /// Checks the journal survives whenever unresolved helpers still need it.
    ///
    /// The journal is the only durable record of unresolved helpers, so it
    /// must survive whenever the promotion could not be persisted and cleanup
    /// did not verify. This is the finding's guard: a regression that clears
    /// the journal here fails on the missing file.
    fn assert_journal_policy(&self) {
        if self.journal_guard.is_none() || !self.case.helpers_unresolved() {
            return;
        }
        assert!(
            self.ledger
                .journal_path()
                .is_some_and(|reference| camino::Utf8Path::new(reference.as_str()).exists()),
            "the journal must be kept while helper cleanup is unresolved"
        );
    }
}

/// Inputs that decide how one scripted finish run is driven.
struct FinishRun {
    /// Scripted case, which decides whether cleanup waits for a second signal.
    case: RetentionCase,
    /// Cancellation handle the interrupted case signals.
    handle: Option<CancelHandle>,
    /// Backend the canceller polls before sending its signal.
    observer: FakeBackend,
}

/// Drives `finish_success`, sending an interrupt for a cancelled cleanup.
async fn run_finish(
    orchestrator: InitOrchestrator<FakeBackend, ScriptedRunner, FakeWriter>,
    context: &InitContext<'_>,
    run: FinishRun,
) -> Result<InitOutcome, InitError<FakeError>> {
    // An interrupted cleanup stops only on a signal that raises the count
    // above the baseline captured when `repeated()` was called. The first
    // signal was already published, so wait until cleanup is in progress,
    // then send the second; the synchronous baseline capture makes the
    // ordering independent of the first poll.
    let FinishRun {
        case,
        handle,
        observer,
    } = run;
    let canceller = handle
        .filter(|_| matches!(case.cleanup_mode(), CleanupMode::Pending))
        .map(|signal_handle| {
            tokio::spawn(async move {
                while observer.cleanup_calls() == 0 {
                    tokio::task::yield_now().await;
                }
                signal_handle.cancel(Signal::Terminate);
            })
        });
    let volume_handle = volume();
    let result = orchestrator.finish_success(context, &volume_handle).await;
    if let Some(task) = canceller {
        task.await.expect("the canceller task should finish");
    }
    result
}

#[rstest]
#[case::success(RetentionCase::Success, None::<&[&str]>)]
#[case::failed_cleanup(
    RetentionCase::FailedCleanup,
    Some(&["retained", "cleanup"] as &[&str])
)]
#[case::config_write_failure(
    RetentionCase::ConfigWriteFailure,
    Some(&[
        "the new volume vol-1 is retained; configure it with default_volume_id = \"vol-1\" \
         or SCW_DEFAULT_VOLUME_ID=vol-1, then run `mriya recover` to confirm it",
    ] as &[&str])
)]
#[case::unpersistable(
    RetentionCase::Unpersistable,
    Some(&["retained", "journal was removed"] as &[&str])
)]
#[case::unpersistable_and_failed_cleanup(
    RetentionCase::UnpersistableAndFailedCleanup,
    Some(&[
        "retained",
        "cleanup also failed",
        "may still record the volume as owned",
        "only durable record of those helpers",
        "run `mriya recover` to finish them",
        "preserves the formatted volume",
    ] as &[&str])
)]
#[case::unpersistable_and_interrupted(
    RetentionCase::UnpersistableAndInterrupted,
    Some(&[
        "retained",
        "interrupted",
        "may still record the volume as owned",
        "only durable record of those helpers",
        "preserves the formatted volume",
    ] as &[&str])
)]
#[case::signalled(
    RetentionCase::Signalled,
    Some(&["SIGINT", "retained"] as &[&str])
)]
#[tokio::test]
async fn retention_reports_the_outcome_and_keeps_the_volume(
    #[case] case: RetentionCase,
    #[case] expected_fragments: Option<&[&str]>,
) {
    let run = RetentionRun::start(case).await;
    run.assert_outcome(expected_fragments);
}
