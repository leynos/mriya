//! Cancellation and journal-settlement outcomes for the init finish path.

use super::*;
use crate::init::retain::tests::{ledger_with_journal, orchestrator, request, volume};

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
    // when constructed and waits for the next one.
    handle.cancel(Signal::Interrupt);
    let context = context(&request, &ledger, &cancellation);
    let volume = volume();

    let mut future = Box::pin(orchestrator.finish_success(&context, &volume));
    // Poll once before signalling so cleanup constructs `repeated` and
    // captures its baseline. A pending cleanup cannot complete on that poll.
    let mut task = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(
        future.as_mut().poll(&mut task).is_pending(),
        "pending cleanup must wait before the second signal"
    );
    handle.cancel(Signal::Terminate);
    let error = tokio::time::timeout(std::time::Duration::from_secs(5), future)
        .await
        .expect("an interrupted cleanup must finish promptly")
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
        message, recovery, ..
    } = &error
    else {
        panic!("a completed cleanup must report a cancellation: {error:?}");
    };
    let rendered = message.to_string();
    for fragment in expected {
        assert!(
            rendered.contains(fragment),
            "`{fragment}` must appear in: {rendered}"
        );
    }
    let path = journal_path(&ledger);
    if keeps_journal {
        assert!(recovery.is_some(), "{rendered}");
        assert!(path.exists(), "the journal must remain on disk: {rendered}");
    } else {
        assert!(recovery.is_none(), "{rendered}");
        assert!(!path.exists(), "the journal must be removed: {rendered}");
    }
}

/// Resolves the ledger's journal reference to its on-disk path.
///
/// The domain exposes only an opaque reference; the fixture's sink is the
/// file-backed journal, so the reference is the path text it was built from.
fn journal_path(ledger: &crate::ownership::ResourceLedger) -> camino::Utf8PathBuf {
    camino::Utf8PathBuf::from(
        ledger
            .journal_path()
            .expect("the ledger is journal-backed")
            .as_str(),
    )
}

/// A cancellation that keeps a journal names the recovery reason, while a
/// cancellation with no journal carries no recovery instruction.
#[test]
fn a_cancelled_retention_renders_the_kept_journal_only_when_one_remains() {
    let orchestrator = orchestrator(
        FakeBackend::new(CleanupMode::Completed),
        FakeWriter::new(true),
    );
    let request = request();
    let cancellation = Cancellation::never();
    let volume = volume();
    let (_temp, ledger) = ledger_with_journal();
    let kept = context(&request, &ledger, &cancellation);

    let error = orchestrator.cancelled_after_cleanup(&kept, &volume, Signal::Interrupt);
    let rendered = error.to_string();
    let reference = ledger
        .journal_path()
        .expect("the journal-backed ledger names its journal")
        .into_inner();
    assert!(
        rendered.contains("SIGINT received during cleanup"),
        "{rendered}"
    );
    assert!(rendered.contains(&reference), "{rendered}");
    assert!(rendered.contains("mriya recover"), "{rendered}");

    let memory = ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
        "fr-par-1", "project",
    ));
    let memory_context = context(&request, &memory, &cancellation);
    let memory_error =
        orchestrator.cancelled_after_cleanup(&memory_context, &volume, Signal::Interrupt);
    let memory_rendered = memory_error.to_string();
    assert!(
        memory_rendered.contains("recording it failed"),
        "{memory_rendered}"
    );
    assert!(
        !memory_rendered.contains("mriya recover"),
        "no recovery instruction belongs without a journal: {memory_rendered}"
    );
}
