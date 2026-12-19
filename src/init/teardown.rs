//! Teardown policy for the init helper instance.
//!
//! The helper exists only to format the new cache volume, so its lifetime ends
//! when the work closure resolves. Both `mriya init` and `mriya run` share the
//! provisioned scope in [`crate::provisioned`]: it borrows the helper during
//! the work and consumes it for teardown, so a resolved outcome cannot skip
//! cleanup.
//!
//! The policy is ownership-aware rather than handle-based. A successful format
//! promotes the volume to `Retained` before cleanup, so cleanup detaches but
//! never deletes the user's cache. A failed work closure deletes an `Owned`
//! volume, except when formatting may already have started: the format marker
//! then promotes it to `Retained` too, matching what `mriya recover` does with
//! the same marker. The cleanup outcome is recorded for the caller, which
//! composes the primary failure with any residue.

use std::sync::{Mutex, PoisonError};

use super::{CleanupOutcome, InitError, InitOrchestrator, InitOutcome, finish::InitContext};
use crate::{
    backend::Backend,
    config_store::ConfigWriter,
    ownership::{Disposition, ResourceKind, ResourceLedger},
    provisioned::TeardownCause,
    sync::CommandRunner,
    volume::{VolumeBackend, VolumeHandle},
};

/// Promotes the created cache volume once formatting may have started.
///
/// Only the volume this run created is promoted: the helper instance's root
/// volume is a separate owned allocation that cleanup must still delete. The
/// in-memory disposition is what this process's cleanup acts on. A persistence
/// failure still leaves the journal's `format_pending` marker set, which is the
/// signal `mriya recover` uses to preserve the volume, so the promotion is
/// deliberately best-effort here.
fn preserve_possibly_formatted(ledger: &ResourceLedger, volume: &VolumeHandle) {
    if !ledger.has_format_pending() {
        return;
    }
    let is_owned = ledger
        .find(ResourceKind::InstanceVolume, &volume.id)
        .is_some_and(|entry| entry.disposition == Disposition::Owned);
    if is_owned {
        let _promoted = ledger.promote(
            ResourceKind::InstanceVolume,
            &volume.id,
            Disposition::Retained,
        );
    }
}

/// What one init teardown produced.
///
/// A successful teardown stores the completed result; a failed work closure
/// stores the cleanup outcome for the caller to compose with its primary
/// failure.
#[derive(Debug, Default)]
pub(super) struct TeardownOutcome {
    /// The verified or unverified cleanup result.
    pub(super) cleanup: Option<CleanupOutcome>,
    /// The completed init result after a successful teardown.
    pub(super) completed: Option<InitOutcome>,
}

/// The helper and context whose teardown policy is being applied.
#[derive(Clone, Copy)]
pub(super) struct TeardownScope<'a, 'b> {
    /// The init workflow's request, ledger, and cancellation view.
    pub(super) context: &'a InitContext<'b>,
    /// The cache volume this run created.
    pub(super) volume: &'a VolumeHandle,
}

impl<B, R, W> InitOrchestrator<B, R, W>
where
    B: Backend + VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
    W: ConfigWriter,
{
    /// Applies the teardown policy for the outcome the scope resolved.
    ///
    /// A successful format runs the success policy: promote the volume, clean
    /// up the helper, and record the volume identifier. A failed work closure
    /// runs the ownership-aware cleanup and records its outcome; the caller
    /// composes that outcome with the primary failure, so a cleanup failure is
    /// reported with its typed residue rather than replacing the failure that
    /// triggered it.
    ///
    /// A failed cleanup after a failed work closure is recorded rather than
    /// reported to the scope, because the primary error is still the reason
    /// the run failed. The caller always consults the recorded outcome, so the
    /// residue is not lost.
    pub(super) async fn tear_down(
        &self,
        scope: TeardownScope<'_, '_>,
        cause: TeardownCause,
        outcome: &Mutex<TeardownOutcome>,
    ) -> Result<(), InitError<B::Error>> {
        match cause {
            TeardownCause::WorkSucceeded => {
                let completed = self.finish_success(scope.context, scope.volume).await?;
                outcome
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .completed = Some(completed);
                Ok(())
            }
            TeardownCause::WorkFailed => {
                // A signal that killed mkfs, or a format failure whose marker
                // could not be cleared, may have left a filesystem behind.
                // Recovery preserves a volume while the marker is set, so the
                // cancellation path must make the same choice before cleanup
                // reads the ledger.
                preserve_possibly_formatted(scope.context.ledger, scope.volume);
                let cleanup = self
                    .cleanup(scope.context.ledger, scope.context.cancellation)
                    .await;
                outcome
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .cleanup = Some(cleanup);
                Ok(())
            }
        }
    }
}

/// Takes the completed outcome the success teardown stored.
///
/// The scope's success path always runs the success teardown, which stores the
/// outcome before returning; a missing value means the policy and the scope
/// disagreed, and that is reported rather than panicking.
pub(super) fn take_completed<BackendError>(
    outcome: &Mutex<TeardownOutcome>,
) -> Result<InitOutcome, InitError<BackendError>>
where
    BackendError: std::error::Error + 'static,
{
    let completed = outcome
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .completed
        .take();
    completed.ok_or_else(|| {
        InitError::Ledger(String::from(
            "the init scope completed without a teardown outcome",
        ))
    })
}

/// Takes the cleanup outcome the failure teardown stored.
///
/// A resolved work failure always runs the failure teardown. If it somehow did
/// not, the interrupted outcome is the safe report: it claims no verification
/// and keeps the journal's recovery guidance.
pub(super) fn take_cleanup_outcome(outcome: &Mutex<TeardownOutcome>) -> CleanupOutcome {
    outcome
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .cleanup
        .take()
        .unwrap_or(CleanupOutcome::Interrupted)
}

#[cfg(test)]
mod tests {
    //! Unit tests for the cause-dependent teardown policy.

    use super::*;
    use crate::{
        cancel::Cancellation,
        init::{
            InitRequest,
            retain::tests::{
                CleanupMode,
                FakeBackend,
                FakeError,
                FakeWriter,
                orchestrator,
                request,
                volume,
            },
        },
        ownership::{AllocationScope, Disposition, ResourceKind, ResourceLedger, ResourceRef},
    };

    /// A ledger holding the volume this run owns before formatting.
    fn ledger() -> ResourceLedger {
        let ledger = ResourceLedger::in_memory(AllocationScope::new("fr-par-1", "project"));
        ledger
            .record(
                ResourceRef::instance_volume("vol-1", "fr-par-1"),
                Disposition::Owned,
            )
            .expect("the in-memory ledger persists");
        ledger
    }

    /// Builds the context the teardown policy receives.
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

    /// Runs one teardown case with the standard fixtures.
    ///
    /// Every case builds the same orchestrator, request, cancellation, and
    /// outcome holder; sharing that setup keeps each test to the policy
    /// assertion that distinguishes it.
    async fn run_teardown(
        backend: &FakeBackend,
        ledger: &ResourceLedger,
        cause: TeardownCause,
    ) -> Result<TeardownOutcome, InitError<FakeError>> {
        let orchestrator = orchestrator(backend.clone(), FakeWriter::new(false));
        let request = request();
        let cancellation = Cancellation::never();
        let context = context(&request, ledger, &cancellation);
        let outcome = Mutex::new(TeardownOutcome::default());
        orchestrator
            .tear_down(
                TeardownScope {
                    context: &context,
                    volume: &volume(),
                },
                cause,
                &outcome,
            )
            .await?;
        Ok(outcome
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    #[tokio::test]
    async fn successful_work_promotes_the_volume_and_cleans_up() {
        let backend = FakeBackend::new(CleanupMode::Completed);
        let ledger = ledger();
        let outcome = run_teardown(&backend, &ledger, TeardownCause::WorkSucceeded)
            .await
            .expect("the success policy should complete");

        assert_eq!(backend.cleanup_calls(), 1, "cleanup must run exactly once");
        assert!(
            outcome.completed.is_some(),
            "a successful teardown must store the completed outcome"
        );
        assert_eq!(
            ledger
                .find(ResourceKind::InstanceVolume, "vol-1")
                .map(|entry| entry.disposition),
            Some(Disposition::Retained),
            "a successful format must promote the volume to retained"
        );
    }

    /// A failed work closure records the cleanup outcome it obtained: the
    /// verified report when cleanup completed, otherwise the failure.
    #[rstest::rstest]
    #[case::verified(CleanupMode::Completed, true)]
    #[case::unverified(CleanupMode::Failed, false)]
    #[tokio::test]
    async fn failed_work_records_the_cleanup_outcome(
        #[case] mode: CleanupMode,
        #[case] is_verified: bool,
    ) {
        let backend = FakeBackend::new(mode);
        let ledger = ledger();
        let outcome = run_teardown(&backend, &ledger, TeardownCause::WorkFailed)
            .await
            .expect("the failure policy should record the outcome");

        assert_eq!(backend.cleanup_calls(), 1, "cleanup must run exactly once");
        assert!(
            outcome.completed.is_none(),
            "a failed work closure must not store a completed outcome"
        );
        let recorded_verified =
            matches!(outcome.cleanup.as_ref(), Some(CleanupOutcome::Completed(_)));
        assert_eq!(
            recorded_verified,
            is_verified,
            "a {mode:?} cleanup must record {} outcome",
            if is_verified {
                "a verified"
            } else {
                "an unverified"
            }
        );
    }

    /// A cancellation that killed mkfs leaves the format marker set, so the
    /// volume may already hold a filesystem and cleanup must preserve it.
    #[tokio::test]
    async fn a_cancelled_format_preserves_the_volume() {
        let backend = FakeBackend::new(CleanupMode::Completed);
        let ledger = ledger();
        // The helper's root volume is another owned allocation; only the
        // cache volume may be preserved.
        ledger
            .record(
                ResourceRef::instance_volume("vol-root", "fr-par-1"),
                Disposition::Owned,
            )
            .expect("the in-memory ledger persists");
        ledger
            .mark_format_pending("vol-1")
            .expect("the in-memory ledger records the marker");

        run_teardown(&backend, &ledger, TeardownCause::WorkFailed)
            .await
            .expect("the failure policy should record the outcome");

        assert_eq!(
            backend.preserved_ids(),
            vec![String::from("vol-1")],
            "a possibly formatted volume must be preserved"
        );
        assert_eq!(
            backend.removed_ids(),
            vec![String::from("vol-root")],
            "the helper's root volume must still be deleted"
        );
        assert_eq!(
            ledger
                .find(ResourceKind::InstanceVolume, "vol-1")
                .map(|entry| entry.disposition),
            Some(Disposition::Retained)
        );
    }

    /// A cancellation before formatting began leaves the volume unformatted,
    /// so it is safe to delete instead of leaking it.
    #[tokio::test]
    async fn a_cancellation_before_formatting_deletes_the_volume() {
        let backend = FakeBackend::new(CleanupMode::Completed);
        let ledger = ledger();

        run_teardown(&backend, &ledger, TeardownCause::WorkFailed)
            .await
            .expect("the failure policy should record the outcome");

        assert_eq!(
            backend.removed_ids(),
            vec![String::from("vol-1")],
            "an unformatted volume must be deleted"
        );
        assert!(
            backend.preserved_ids().is_empty(),
            "nothing is retained before formatting starts"
        );
        assert_eq!(
            ledger
                .find(ResourceKind::InstanceVolume, "vol-1")
                .map(|entry| entry.disposition),
            Some(Disposition::Owned)
        );
    }

    #[tokio::test]
    async fn a_failed_cleanup_after_success_reports_the_retention_failure() {
        let backend = FakeBackend::new(CleanupMode::Failed);
        let ledger = ledger();

        let error = run_teardown(&backend, &ledger, TeardownCause::WorkSucceeded)
            .await
            .expect_err("a failed cleanup must surface");

        let rendered = error.to_string();
        assert!(rendered.contains("retained"), "{rendered}");
        assert!(rendered.contains("cleanup"), "{rendered}");
        assert_eq!(backend.cleanup_calls(), 1, "cleanup must run exactly once");
    }
}
