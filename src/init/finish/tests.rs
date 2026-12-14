//! Unit tests for the failure and cancellation cleanup outcomes.

use rstest::rstest;

use super::*;
use crate::{
    CancelHandle,
    cancel::Signal,
    cleanup::{CleanupFailure, CleanupReport},
    init::{
        InitErrorKind,
        retain::tests::{
            CleanupMode,
            FakeBackend,
            FakeError,
            FakeWriter,
            ledger_with_journal,
            orchestrator,
            request,
            volume,
        },
    },
    ownership::{Disposition, ResourceKind, ResourceLedger, ResourceRef},
};

fn context<'a>(
    request: &'a InitRequest,
    ledger: &'a ResourceLedger,
    cancellation: &'a Cancellation,
) -> InitContext<'a> {
    InitContext {
        request,
        ledger,
        cancellation,
    }
}

/// A cleanup outcome that could not verify its postconditions.
fn unverified_cleanup() -> CleanupFailure {
    let mut failure = CleanupFailure::new();
    failure.add_cause("cleanup denied");
    failure
}

/// Records `vol-1` as owned, promoting it to retained when asked.
fn record_volume(ledger: &ResourceLedger, is_retained: bool) {
    ledger
        .record(
            ResourceRef::instance_volume("vol-1", "fr-par-1"),
            Disposition::Owned,
        )
        .expect("the ledger accepts the record");
    if is_retained {
        ledger
            .promote(ResourceKind::InstanceVolume, "vol-1", Disposition::Retained)
            .expect("the recorded volume can be promoted");
    }
}

/// A failure after the volume was created reports the cleanup residue, whether
/// cleanup verified a deletion or could not verify its work.
#[rstest]
#[case::deleted(
    CleanupOutcome::Completed(CleanupReport::default()),
    &["was deleted"] as &[&str]
)]
#[case::unverified(
    CleanupOutcome::Failed(unverified_cleanup()),
    &["may remain", "cleanup failed"] as &[&str]
)]
#[test]
fn a_failure_after_the_volume_reports_the_cleanup_residue(
    #[case] outcome: CleanupOutcome,
    #[case] expected: &[&str],
) {
    let request = request();
    let ledger = ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
        "fr-par-1", "project",
    ));
    let cancellation = Cancellation::never();
    let context = context(&request, &ledger, &cancellation);

    let error =
        finish_failure_after_volume(&context, &volume(), InitError::Volume(FakeError), outcome);

    let rendered = error.to_string();
    for fragment in expected {
        assert!(
            rendered.contains(fragment),
            "`{fragment}` must appear in: {rendered}"
        );
    }
    assert_eq!(error.kind(), InitErrorKind::Volume);
}

#[tokio::test]
async fn a_failure_before_the_volume_is_reported_unchanged() {
    let backend = FakeBackend::new(CleanupMode::Completed);
    let orchestrator = orchestrator(backend, FakeWriter::new(false));
    let request = request();
    let ledger = ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
        "fr-par-1", "project",
    ));
    let cancellation = Cancellation::never();
    let context = context(&request, &ledger, &cancellation);

    let error = orchestrator
        .finish_failure_without_volume(&context, FakeError)
        .await;

    assert!(matches!(error, InitError::Volume(FakeError)), "{error:?}");
}

/// A kept journal turns the allocation-less failure into a volume-context
/// wrapper; the typed primary must survive in its source chain.
#[tokio::test]
async fn a_kept_journal_keeps_the_typed_volume_cause() {
    let backend = FakeBackend::new(CleanupMode::Completed);
    let orchestrator = orchestrator(backend, FakeWriter::new(false));
    let request = request();
    let (_temp, ledger) = ledger_with_journal();
    ledger
        .mark_outcome_unknown()
        .expect("the journal accepts the unknown outcome");
    let cancellation = Cancellation::never();
    let context = context(&request, &ledger, &cancellation);

    let error = orchestrator
        .finish_failure_without_volume(&context, FakeError)
        .await;

    let InitError::AfterVolume {
        cause: Some(cause), ..
    } = &error
    else {
        panic!("a kept journal must wrap the primary failure: {error:?}");
    };
    let primary = cause
        .downcast_ref::<InitError<FakeError>>()
        .expect("the source must keep the typed volume failure");
    assert!(
        matches!(primary, InitError::Volume(FakeError)),
        "the source must be the volume-creation failure: {primary:?}"
    );
}

#[tokio::test]
async fn a_failure_before_the_volume_with_a_failed_cleanup_names_the_allocation() {
    let backend = FakeBackend::new(CleanupMode::Failed);
    let orchestrator = orchestrator(backend, FakeWriter::new(false));
    let request = request();
    let ledger = ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
        "fr-par-1", "project",
    ));
    let cancellation = Cancellation::never();
    let context = context(&request, &ledger, &cancellation);

    let error = orchestrator
        .finish_failure_without_volume(&context, FakeError)
        .await;

    let rendered = error.to_string();
    assert!(rendered.contains("may remain"), "{rendered}");
}

#[tokio::test]
async fn an_interrupted_initialization_reports_the_signal() {
    let backend = FakeBackend::new(CleanupMode::Completed);
    let orchestrator = orchestrator(backend, FakeWriter::new(false));
    let request = request();
    let ledger = ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
        "fr-par-1", "project",
    ));
    let (handle, cancellation) = crate::CancelHandle::channel(crate::sync::kill_active_children);
    handle.cancel(Signal::Interrupt);
    let context = context(&request, &ledger, &cancellation);

    let error = orchestrator.finish_cancelled(&context).await;

    let rendered = error.to_string();
    assert!(rendered.contains("SIGINT"), "{rendered}");
    assert!(rendered.contains("cleaned up"), "{rendered}");
}

/// A cancellation that arrived after the format marker was set leaves the
/// volume retained; the note must name it so the operator can configure the
/// surviving cache.
#[test]
fn a_cancelled_run_after_formatting_names_the_retained_volume() {
    let request = request();
    let ledger = ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
        "fr-par-1", "project",
    ));
    record_volume(&ledger, true);
    let cancellation = Cancellation::never();
    let context = context(&request, &ledger, &cancellation);

    let error = finish_cancelled_after::<FakeError>(
        &context,
        CleanupOutcome::Completed(CleanupReport::default()),
    );

    let rendered = error.to_string();
    assert!(rendered.contains("vol-1"), "{rendered}");
    assert!(rendered.contains("retained"), "{rendered}");
    assert!(
        rendered.contains("default_volume_id = \"vol-1\""),
        "the note must say how to configure the retained volume: {rendered}"
    );
}

/// A second signal during cleanup stops it; the message must still name the
/// retained volume and the journal recovery can replay.
#[tokio::test]
async fn an_interrupted_success_cleanup_names_the_retained_volume() {
    let backend = FakeBackend::new(CleanupMode::Pending);
    let orchestrator = orchestrator(backend, FakeWriter::new(false));
    let request = request();
    let (_temp, ledger) = ledger_with_journal();
    record_volume(&ledger, false);
    let (handle, cancellation) = CancelHandle::channel(crate::sync::kill_active_children);
    // The first signal starts the cancellation; `repeated` captures its count
    // when cleanup begins and waits for the next one.
    handle.cancel(Signal::Interrupt);
    let context = context(&request, &ledger, &cancellation);
    let volume = volume();

    let future = orchestrator.finish_success(&context, &volume);
    tokio::pin!(future);
    tokio::select! {
        result = &mut future => panic!("cleanup must wait for the second signal: {result:?}"),
        () = tokio::task::yield_now() => {}
    }
    handle.cancel(Signal::Terminate);
    let error = future
        .await
        .expect_err("an interrupted cleanup must not report success");

    let rendered = error.to_string();
    for expected in [
        "interrupted",
        "vol-1",
        "default_volume_id",
        "SCW_DEFAULT_VOLUME_ID",
        "journal:",
    ] {
        assert!(
            rendered.contains(expected),
            "`{expected}` must appear in: {rendered}"
        );
    }
}

/// How the ledger is left when a cancellation's cleanup completes.
#[derive(Clone, Copy, Debug)]
enum CancelCase {
    /// A possibly formatted volume was promoted and is not configured.
    RetainedUnconfigured,
    /// A never-formatted volume was deleted and verified gone.
    UnformattedDeleted,
    /// An allocation outcome is unknown, so the tag must survive.
    UnknownOutcome,
}

impl CancelCase {
    /// Builds the journal-backed ledger this case describes.
    fn ledger(self) -> (tempfile::TempDir, ResourceLedger) {
        let (temp, ledger) = ledger_with_journal();
        record_volume(&ledger, matches!(self, Self::RetainedUnconfigured));
        if matches!(self, Self::UnknownOutcome) {
            ledger
                .mark_outcome_unknown()
                .expect("the journal accepts the unknown outcome");
        }
        (temp, ledger)
    }
}

/// A completed cleanup settles the journal only when no retained volume is
/// waiting for configuration and the allocation outcome is known.
#[rstest]
#[case::retained(
    CancelCase::RetainedUnconfigured,
    true,
    &["not configured", "journal was kept"] as &[&str]
)]
#[case::deleted(
    CancelCase::UnformattedDeleted,
    false,
    &["provisioned resources were cleaned up"] as &[&str]
)]
#[case::unknown(
    CancelCase::UnknownOutcome,
    true,
    &["allocation outcome is unknown", "journal was kept"] as &[&str]
)]
#[test]
fn a_cancelled_run_settles_the_journal_only_when_safe(
    #[case] case: CancelCase,
    #[case] keeps_journal: bool,
    #[case] expected: &[&str],
) {
    let (_temp, ledger) = case.ledger();
    let request = request();
    let cancellation = Cancellation::never();
    let context = context(&request, &ledger, &cancellation);

    let error = finish_cancelled_after::<FakeError>(
        &context,
        CleanupOutcome::Completed(CleanupReport::default()),
    );

    let InitError::Cancelled {
        message, journal, ..
    } = &error
    else {
        panic!("a completed cleanup must report a cancellation: {error:?}");
    };
    for fragment in expected {
        assert!(
            message.contains(fragment),
            "`{fragment}` must appear in: {message}"
        );
    }
    let path = ledger.journal_path().expect("the ledger is journal-backed");
    if keeps_journal {
        assert_eq!(journal.as_ref(), Some(&path), "{message}");
        assert!(path.exists(), "the journal must remain on disk: {message}");
    } else {
        assert!(journal.is_none(), "{message}");
        assert!(!path.exists(), "the journal must be removed: {message}");
    }
}

/// A failure after a possibly formatted volume was retained keeps the journal:
/// it is the only durable pointer to the preserved cache.
#[test]
fn a_failure_after_a_retained_volume_keeps_the_journal() {
    let (_temp, ledger) = ledger_with_journal();
    record_volume(&ledger, true);
    let request = request();
    let cancellation = Cancellation::never();
    let context = context(&request, &ledger, &cancellation);

    let error = finish_failure_after_volume(
        &context,
        &volume(),
        InitError::Volume(FakeError),
        CleanupOutcome::Completed(CleanupReport::default()),
    );

    let rendered = error.to_string();
    assert!(rendered.contains("retained"), "{rendered}");
    assert!(rendered.contains("not configured"), "{rendered}");
    let path = ledger.journal_path().expect("the ledger is journal-backed");
    assert!(
        path.exists(),
        "the journal must remain for the retained volume"
    );
}

/// A never-formatted volume cleanup verified deleted leaves nothing to replay,
/// so its journal is removed as before.
#[test]
fn a_failure_after_a_verified_deletion_removes_the_journal() {
    let (_temp, ledger) = ledger_with_journal();
    record_volume(&ledger, false);
    let request = request();
    let cancellation = Cancellation::never();
    let context = context(&request, &ledger, &cancellation);

    let error = finish_failure_after_volume(
        &context,
        &volume(),
        InitError::Volume(FakeError),
        CleanupOutcome::Completed(CleanupReport::default()),
    );

    let rendered = error.to_string();
    assert!(rendered.contains("was deleted"), "{rendered}");
    let path = ledger.journal_path().expect("the ledger is journal-backed");
    assert!(
        !path.exists(),
        "a verified deletion leaves no journal to replay"
    );
}
