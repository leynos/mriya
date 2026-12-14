//! Scripted retention outcomes for the init success path.

use std::sync::Arc;

use rstest::rstest;

use super::{
    CleanupMode,
    FailingSink,
    FakeBackend,
    FakeWriter,
    ledger_with_owned_volume,
    orchestrator,
    request,
    volume,
};
use crate::{
    Cancellation,
    cancel::{CancelHandle, Signal},
    init::finish::InitContext,
    ownership::{Disposition, LedgerSink, ResourceKind},
};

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
    /// A signal arrives before the outcome is written.
    Signalled,
}

impl RetentionCase {
    /// The cleanup outcome the fake backend reports.
    fn cleanup_mode(self) -> CleanupMode {
        if matches!(
            self,
            Self::FailedCleanup | Self::UnpersistableAndFailedCleanup
        ) {
            CleanupMode::Failed
        } else {
            CleanupMode::Completed
        }
    }

    /// Whether the configuration writer rejects the write.
    fn writer_fails(self) -> bool { matches!(self, Self::ConfigWriteFailure) }

    /// The journal sink this case installs, if any.
    fn sink(self) -> Option<Arc<dyn LedgerSink>> {
        matches!(
            self,
            Self::Unpersistable | Self::UnpersistableAndFailedCleanup
        )
        .then(|| Arc::new(FailingSink) as Arc<dyn LedgerSink>)
    }

    /// Builds the cancellation view, signalling it for the signal case.
    fn cancellation(self) -> (Option<CancelHandle>, Cancellation) {
        if matches!(self, Self::Signalled) {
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
            Self::FailedCleanup | Self::Unpersistable | Self::UnpersistableAndFailedCleanup => 0,
            Self::Success | Self::ConfigWriteFailure | Self::Signalled => 1,
        }
    }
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
    Some(&["retained", "cleanup also failed", "journal was removed"] as &[&str])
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
    let backend = FakeBackend::new(case.cleanup_mode());
    let writer = FakeWriter::new(case.writer_fails());
    let orchestrator = orchestrator(backend.clone(), writer.clone());
    let request = request();
    let ledger = ledger_with_owned_volume(case.sink());
    let (_handle, cancellation) = case.cancellation();
    let context = InitContext {
        request: &request,
        ledger: &ledger,
        cancellation: &cancellation,
    };

    let result = orchestrator.finish_success(&context, &volume()).await;

    if let Some(fragments) = expected_fragments {
        let error = result.expect_err("this case must report a failure");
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
    } else {
        let outcome = result.expect("retention must succeed");
        assert_eq!(outcome.volume_id, "vol-1");
        assert_eq!(
            ledger
                .find(ResourceKind::InstanceVolume, "vol-1")
                .map(|entry| entry.disposition),
            Some(Disposition::Retained)
        );
    }
    assert_eq!(writer.write_attempts(), case.expected_writes());
    assert_eq!(backend.cleanup_calls(), 1);
}
