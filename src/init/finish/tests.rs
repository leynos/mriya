//! Unit tests for the failure and cancellation cleanup outcomes.

use super::*;
use crate::{
    cleanup::{CleanupFailure, CleanupReport},
    init::retain::tests::{
        CleanupMode,
        FakeBackend,
        FakeError,
        FakeWriter,
        orchestrator,
        request,
        volume,
    },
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

#[test]
fn a_failure_after_the_volume_notes_that_it_was_deleted() {
    let request = request();
    let ledger = ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
        "fr-par-1", "project",
    ));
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
    assert_eq!(error.kind(), InitErrorKind::Volume);
}

#[test]
fn a_failure_with_an_unverified_cleanup_keeps_the_residual_note() {
    let request = request();
    let ledger = ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
        "fr-par-1", "project",
    ));
    let cancellation = Cancellation::never();
    let context = context(&request, &ledger, &cancellation);

    let error = finish_failure_after_volume(
        &context,
        &volume(),
        InitError::Volume(FakeError),
        CleanupOutcome::Failed(unverified_cleanup()),
    );

    let rendered = error.to_string();
    assert!(rendered.contains("may remain"), "{rendered}");
    assert!(rendered.contains("cleanup failed"), "{rendered}");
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
    let (handle, cancellation) = crate::CancelHandle::channel();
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
    ledger.record(
        crate::ownership::ResourceRef::instance_volume("vol-1", "fr-par-1"),
        crate::ownership::Disposition::Owned,
    );
    ledger
        .promote(
            crate::ownership::ResourceKind::InstanceVolume,
            "vol-1",
            crate::ownership::Disposition::Retained,
        )
        .expect("the recorded volume can be promoted");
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
