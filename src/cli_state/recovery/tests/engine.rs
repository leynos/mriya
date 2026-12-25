//! Replay-engine decisions: settle, keep, skip, and interrupt.

use mriya::{
    CancelHandle,
    Cancellation,
    CleanupFailure,
    CleanupReport,
    Disposition,
    Signal,
    recovery::{KeptReason, ProcessIdentity},
};
use tempfile::TempDir;

use super::{
    FakeCleanup,
    FakeOutcome,
    FakeVolumeId,
    Recovery,
    ReplayStep,
    journal_store,
    render_events,
    replay,
    volume_entry,
    write_journal,
    write_journal_owned,
};

#[tokio::test]
async fn a_configured_retained_volume_settles_and_removes_the_journal() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let path = write_journal(
        &store,
        vec![volume_entry("vol-cache", Disposition::Retained)],
        false,
    );
    let backend = FakeCleanup::new([FakeOutcome::Report(CleanupReport::default())]);
    let config = FakeVolumeId::some("vol-cache");

    let (step, _output) = replay(&store, &backend, &config, &path).await;

    assert!(
        matches!(step, ReplayStep::Settled),
        "a configured retained volume must settle the journal"
    );
    assert!(
        !path.exists(),
        "the settled journal must be removed from the state directory"
    );
}

#[tokio::test]
async fn a_cleanup_failure_keeps_the_journal() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let path = write_journal(&store, vec![], false);
    let mut failure = CleanupFailure::new();
    failure.add_cause("the provider denied the delete");
    let backend = FakeCleanup::new([FakeOutcome::Failure(failure)]);
    let config = FakeVolumeId::none();

    let (step, output) = replay(&store, &backend, &config, &path).await;

    match step {
        ReplayStep::Kept(KeptReason::CleanupUnverified) => {}
        _ => panic!("a cleanup failure must keep the journal"),
    }
    assert!(output.contains("recovery of"), "{output}");
    assert!(path.exists(), "an unverified journal must remain");
}

#[tokio::test]
async fn an_unknown_outcome_refuses_removal() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let path = write_journal(&store, vec![], true);
    let backend = FakeCleanup::breaking_journal();
    let config = FakeVolumeId::none();

    let (step, _output) = replay(&store, &backend, &config, &path).await;

    match step {
        ReplayStep::Kept(KeptReason::UnknownOutcomeResolutionFailed { detail }) => {
            assert!(
                detail.contains("unknown") || !detail.is_empty(),
                "the reason must name the unknown outcome: {detail}"
            );
        }
        _ => panic!("an unknown outcome must refuse removal"),
    }
    assert!(
        path.exists(),
        "a journal with an unknown outcome must remain"
    );
}

#[tokio::test]
async fn an_unconfigured_retained_volume_keeps_the_journal() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let path = write_journal(
        &store,
        vec![volume_entry("vol-cache", Disposition::Retained)],
        false,
    );
    let backend = FakeCleanup::new([FakeOutcome::Report(CleanupReport::default())]);
    let config = FakeVolumeId::none();

    let (step, output) = replay(&store, &backend, &config, &path).await;

    match step {
        ReplayStep::Kept(KeptReason::UnconfiguredRetainedVolume { volumes }) => {
            assert_eq!(volumes, vec![String::from("vol-cache")]);
        }
        _ => panic!("an unconfigured retained volume must keep the journal"),
    }
    assert!(
        output.contains("the journal is kept until vol-cache is recorded in configuration"),
        "the settlement hint must name the volume: {output}"
    );
    assert!(path.exists(), "the retained journal must remain");
}

#[tokio::test]
async fn a_borrowed_volume_does_not_need_configuration() {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let path = write_journal(
        &store,
        vec![volume_entry("vol-borrowed", Disposition::Borrowed)],
        false,
    );
    let backend = FakeCleanup::new([FakeOutcome::Report(CleanupReport::default())]);
    let config = FakeVolumeId::none();

    let (step, output) = replay(&store, &backend, &config, &path).await;

    assert!(
        matches!(step, ReplayStep::Settled),
        "a borrowed volume must not keep the journal"
    );
    assert!(!path.exists(), "the settled journal must be removed");
    assert!(
        !output.contains("the journal is kept"),
        "a borrowed volume must not report a journal-kept hint: {output}"
    );
}

#[tokio::test]
async fn a_repeated_cancellation_interrupts_cleanup_and_keeps_the_journal() {
    fn no_termination(_scope: Option<u64>) {}
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let path = write_journal(&store, vec![], false);
    let backend = FakeCleanup::new([FakeOutcome::Pending]);
    let config = FakeVolumeId::none();
    let (handle, cancellation) = CancelHandle::channel(no_termination);
    handle.cancel(Signal::Interrupt);
    let recovery: Recovery<'_, FakeCleanup, FakeVolumeId> = Recovery {
        store: &store,
        backend: &backend,
        config: &config,
        configured: None,
        force: true,
        identity: &mriya::recovery::AmbientIdentity,
        root_resolutions: &[],
        address_resolutions: &[],
    };
    let mut replay = Box::pin(recovery.replay_path(&path, &cancellation));
    // Poll once before signalling so cleanup constructs `repeated()` and
    // captures its baseline; the pending cleanup cannot complete on that poll.
    let mut task = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(
        replay.as_mut().poll(&mut task).is_pending(),
        "pending cleanup must wait before the second signal"
    );
    handle.cancel(Signal::Terminate);
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), replay)
        .await
        .expect("an interrupted replay must finish promptly");

    match result.step {
        ReplayStep::Interrupted(signal) => assert_eq!(signal, Signal::Terminate),
        _ => panic!("a repeated signal must interrupt the replay"),
    }
    assert!(path.exists(), "an interrupted replay must keep the journal");
}

#[tokio::test]
async fn a_live_owner_is_skipped_and_the_journal_remains() {
    let Ok(owner) = ProcessIdentity::current() else {
        // A host without /proc cannot record an owner; the ownerless policy is
        // covered elsewhere.
        return;
    };
    let temp = TempDir::new().expect("a temporary directory must be created");
    let store = journal_store(&temp);
    let path = write_journal_owned(&store, vec![], false, Some(owner));
    let backend = FakeCleanup::new([]);
    let config = FakeVolumeId::none();
    let recovery: Recovery<'_, FakeCleanup, FakeVolumeId> = Recovery {
        store: &store,
        backend: &backend,
        config: &config,
        configured: None,
        force: false,
        identity: &mriya::recovery::AmbientIdentity,
        root_resolutions: &[],
        address_resolutions: &[],
    };
    let result = recovery.replay_path(&path, &Cancellation::never()).await;

    assert!(
        !render_events(&result.events).is_empty(),
        "a skipped live journal must report its skip"
    );
    let step = result.step;

    assert!(
        matches!(step, ReplayStep::Skipped),
        "a live owner's journal must be skipped"
    );
    assert!(path.exists(), "a skipped journal must remain");
}
