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

mod cancellation;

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
    let path = journal_path(&ledger);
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
    let path = journal_path(&ledger);
    assert!(
        !path.exists(),
        "a verified deletion leaves no journal to replay"
    );
}

/// A completed cleanup's warnings reach the operator on both failure paths.
///
/// Without this, a cleanup that verified its postconditions but reported a
/// non-fatal warning would lose that diagnostic whenever a work failure was
/// the primary cause: the operator would see only the primary error and the
/// journal note.
#[rstest]
#[case::after_volume(true)]
#[case::before_volume(false)]
fn completed_cleanup_warnings_survive_the_failure(#[case] has_volume: bool) {
    let request = request();
    let ledger = ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
        "fr-par-1", "project",
    ));
    let cancellation = Cancellation::never();
    let context = context(&request, &ledger, &cancellation);
    let mut report = CleanupReport::default();
    report
        .warnings
        .push(String::from("the journal could not be rewritten"));

    let error = if has_volume {
        let volume = volume();
        ledger
            .record(
                ResourceRef::instance_volume("vol-1", "fr-par-1"),
                Disposition::Owned,
            )
            .expect("the ledger records the volume");
        finish_failure_after_volume(
            &context,
            &volume,
            InitError::Volume(FakeError),
            CleanupOutcome::Completed(report),
        )
    } else {
        finish_failure_without_volume_after(
            &request,
            &ledger,
            FakeError,
            CleanupOutcome::Completed(report),
        )
    };

    let rendered = error.to_string();
    assert!(
        rendered.contains("note: the journal could not be rewritten"),
        "the cleanup warning must reach the diagnostic: {rendered}"
    );
}

/// Resolves the ledger's journal reference to its on-disk path.
///
/// The domain exposes only an opaque reference; the fixture's sink is the
/// file-backed journal, so the reference is the path text it was built from.
fn journal_path(ledger: &ResourceLedger) -> camino::Utf8PathBuf {
    camino::Utf8PathBuf::from(
        ledger
            .journal_path()
            .expect("the ledger is journal-backed")
            .as_str(),
    )
}
