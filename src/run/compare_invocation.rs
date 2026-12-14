//! Classifying one paired invocation and tearing down on failure.
//!
//! The comparison keeps the schedule in its own module; this module owns what
//! a finished or failed invocation means and how its failure is torn down.

use super::{
    RunError,
    RunOrchestrator,
    RunRecorder,
    RunStop,
    compare_support::PairedInvocation,
    compare_teardown::ComparisonTarget,
};

/// One invocation's raw result and its authenticated wrapper outcome.
pub(super) struct InvocationExecution {
    /// What the runner returned.
    pub(super) result: Result<crate::sync::RemoteCommandOutput, crate::sync::SyncError>,
    /// Wrapper outcome authenticated from the result and its channel.
    pub(super) wrapper: crate::sync::WrapperOutcome,
}

impl<B, R> RunOrchestrator<B, R>
where
    B: crate::backend::Backend + crate::volume::VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: crate::sync::CommandRunner,
{
    /// Classifies one invocation's result, tearing down on a stop or error.
    pub(super) async fn classify_invocation_result(
        &self,
        invocation: &PairedInvocation<'_>,
        recorder: &mut RunRecorder<'_>,
        execution: InvocationExecution,
    ) -> Result<Option<i32>, RunError<B::Error>> {
        let InvocationExecution { result, wrapper } = execution;
        match result {
            Ok(output) if output.exit_code == Some(0) => Ok(None),
            Ok(output) => {
                match wrapper {
                    crate::sync::WrapperOutcome::WrapperFailed => {
                        let reason = crate::run::error::WRAPPER_FAILED_REASON;
                        let message = self
                            .destroy_with_note(
                                ComparisonTarget::new(
                                    invocation.resources.handle,
                                    invocation.resources.request.volume_id.as_deref(),
                                ),
                                &reason,
                                Some(&mut *recorder),
                            )
                            .await;
                        return Err(RunError::WrapperFailed {
                            message: format!("{reason}: {message}"),
                        });
                    }
                    crate::sync::WrapperOutcome::DeadlineExceeded => {
                        let message = self
                            .destroy_with_note(
                                ComparisonTarget::new(
                                    invocation.resources.handle,
                                    invocation.resources.request.volume_id.as_deref(),
                                ),
                                &"the declared lifetime expired during the invocation",
                                Some(&mut *recorder),
                            )
                            .await;
                        return Err(RunStop::Expired.into_error(message));
                    }
                    crate::sync::WrapperOutcome::WorkloadFinished => {}
                }
                Ok(Some(output.exit_code.unwrap_or(1)))
            }
            Err(err) => {
                let deadline_stop = matches!(&err, crate::sync::SyncError::DeadlineExceeded { .. });
                let message = self
                    .destroy_with_note(
                        ComparisonTarget::new(
                            invocation.resources.handle,
                            invocation.resources.request.volume_id.as_deref(),
                        ),
                        &err,
                        Some(&mut *recorder),
                    )
                    .await;
                if deadline_stop {
                    Err(RunStop::Expired.into_error(message))
                } else {
                    Err(RunError::Remote {
                        message,
                        source: err,
                    })
                }
            }
        }
    }
}
