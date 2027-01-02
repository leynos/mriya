//! Teardown helpers for a failed comparison step.
//!
//! The comparison hands every failure to the same ownership-aware cleanup;
//! these helpers record its outcome and fold the note into the step's error.

use super::{CleanupOutcome, RunError, RunOrchestrator, RunRecorder, teardown_note};
use crate::ownership::ResourceLedger;

/// The ledger a failed comparison step cleans up through.
#[derive(Clone, Copy)]
pub(super) struct ComparisonTarget<'a> {
    /// The ownership ledger recording the instance and any attached volume.
    pub(super) ledger: &'a ResourceLedger,
}

impl<'a> ComparisonTarget<'a> {
    /// Names the ledger the comparison owns.
    #[must_use]
    pub(super) const fn new(ledger: &'a ResourceLedger) -> Self { Self { ledger } }
}

impl<B, R> RunOrchestrator<B, R>
where
    B: crate::backend::Backend + crate::volume::VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: crate::sync::CommandRunner,
{
    /// Cleans up an instance after a failed comparison step.
    ///
    /// Returns the step's error text with a teardown note appended when
    /// cleanup also failed. Cleanup detaches a configured cache volume before
    /// destroying the instance and retains a resource it could not confirm.
    pub(super) async fn destroy_with_note<E: std::fmt::Display>(
        &self,
        target: ComparisonTarget<'_>,
        err: &E,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> String {
        let cancellation = self.scratch_cancellation();
        let outcome = self.cleanup(target.ledger, &cancellation).await;
        let note = match outcome {
            CleanupOutcome::Completed(_) => None,
            CleanupOutcome::Failed(failure) => {
                teardown_note::report_teardown_failure(&failure);
                Some(failure.to_string())
            }
            CleanupOutcome::Interrupted => {
                Some(String::from(crate::run::error::TEARDOWN_FAILED_NOTE))
            }
        };
        if let Some(active) = recorder {
            let manifest_note = note
                .as_ref()
                .map(|_| String::from(crate::run::error::TEARDOWN_FAILED_NOTE));
            active.record_teardown(note.is_none(), manifest_note, self.clock.as_ref());
        }
        crate::teardown::append_teardown_note(err.to_string(), note.as_ref())
    }

    /// Cleans up after a phase error, preserving the error's variant.
    ///
    /// The teardown note is appended to the primary diagnostic, so a readiness
    /// or mount failure keeps its own variant and source instead of becoming a
    /// teardown error.
    pub(super) async fn fail_after_teardown(
        &self,
        target: ComparisonTarget<'_>,
        error: RunError<B::Error>,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> RunError<B::Error> {
        let cancellation = self.scratch_cancellation();
        let outcome = self.cleanup(target.ledger, &cancellation).await;
        let note = match outcome {
            CleanupOutcome::Completed(_) | CleanupOutcome::Interrupted => None,
            CleanupOutcome::Failed(failure) => {
                teardown_note::report_teardown_failure(&failure);
                Some(failure)
            }
        };
        if let Some(active) = recorder {
            let manifest_note = note
                .as_ref()
                .map(|_| String::from(crate::run::error::TEARDOWN_FAILED_NOTE));
            active.record_teardown(note.is_none(), manifest_note, self.clock.as_ref());
        }
        error.with_teardown_note(note.as_ref())
    }
}
