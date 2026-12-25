//! Teardown helpers for a failed comparison step.
//!
//! The comparison hands every failure to the same structural teardown policy;
//! these helpers record its outcome and fold the note into the step's error.

use super::{RunError, RunOrchestrator, RunRecorder, lifecycle::RunTeardownError, teardown_note};
use crate::{backend::InstanceHandle, provisioned::TeardownCause};

/// The instance and optional cache volume a failed comparison step disposes of.
#[derive(Clone, Copy)]
pub(super) struct ComparisonTarget<'a> {
    /// The instance to tear down.
    pub(super) handle: &'a InstanceHandle,
    /// The cache volume attached to it, when the request configured one.
    pub(super) volume_id: Option<&'a str>,
}

impl<'a> ComparisonTarget<'a> {
    /// Names the instance and its attached cache volume, if any.
    #[must_use]
    pub(super) const fn new(handle: &'a InstanceHandle, volume_id: Option<&'a str>) -> Self {
        Self { handle, volume_id }
    }
}

impl<B, R> RunOrchestrator<B, R>
where
    B: crate::backend::Backend + crate::volume::VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: crate::sync::CommandRunner,
{
    /// Tears down an instance after a failed comparison step.
    ///
    /// Returns the step's error text with a teardown note appended when
    /// teardown also failed. The teardown uses the failure policy: a configured
    /// cache volume is detached first and retained if the detach cannot be
    /// confirmed.
    pub(super) async fn destroy_with_note<E: std::fmt::Display>(
        &self,
        target: ComparisonTarget<'_>,
        err: &E,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> String {
        let result = self
            .tear_down(
                target.handle.clone(),
                TeardownCause::WorkFailed,
                target.volume_id,
            )
            .await;
        let note = match &result {
            Ok(()) => None,
            Err(failure) => {
                teardown_note::report_teardown_failure(failure);
                Some(match failure {
                    RunTeardownError::Retained(_) => String::from(
                        " (cache detach failed; detachment could not be confirmed, so the instance was retained)",
                    ),
                    RunTeardownError::Destroy(_) => {
                        String::from(crate::run::error::TEARDOWN_FAILED_NOTE)
                    }
                })
            }
        };
        if let Some(active) = recorder {
            active.record_teardown(note.is_none(), note.clone(), self.clock.as_ref());
        }
        crate::teardown::append_teardown_note(err.to_string(), note.as_ref())
    }

    /// Tears down after a phase error, preserving the error's variant.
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
        let result = self
            .tear_down(
                target.handle.clone(),
                TeardownCause::WorkFailed,
                target.volume_id,
            )
            .await;
        let note = match &result {
            Ok(()) => None,
            Err(failure) => {
                teardown_note::report_teardown_failure(failure);
                Some(failure)
            }
        };
        if let Some(active) = recorder {
            let manifest_note = note.map(|_| String::from(crate::run::error::TEARDOWN_FAILED_NOTE));
            active.record_teardown(manifest_note.is_none(), manifest_note, self.clock.as_ref());
        }
        error.with_teardown_note(note)
    }
}
