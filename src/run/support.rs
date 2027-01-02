//! Small helpers shared by the run steps.

use super::{RunError, RunStop, StepFailure};
use crate::{
    cancel::Cancellation,
    sync::{RemoteCommandOutput, SyncError},
};

/// Returns `Cancelled` when a signal has already arrived.
pub(super) fn check_cancelled<BackendError>(
    cancellation: &Cancellation,
) -> Result<(), StepFailure<BackendError>>
where
    BackendError: std::error::Error + 'static,
{
    if cancellation.is_cancelled() {
        return Err(StepFailure::Cancelled);
    }
    Ok(())
}

/// Stops a run whose gate has fired.
pub(super) fn check_gate<BackendError>(
    gate: &super::RunGate,
    stage: &str,
) -> Result<(), StepFailure<BackendError>>
where
    BackendError: std::error::Error + 'static,
{
    if let Some(stop) = gate.stop() {
        return Err(StepFailure::Error(stop.into_error(stop.message(stage))));
    }
    Ok(())
}

/// Classifies a hook run that produced output.
///
/// The wrapper's own outcome is checked before the exit status, because its
/// sentinel is not a status the hook reported.
pub(super) fn classify_hook_output<E: std::error::Error + 'static>(
    output: RemoteCommandOutput,
    program: &str,
) -> Result<Option<String>, RunError<E>> {
    match output.wrapper {
        crate::sync::WrapperOutcome::DeadlineExceeded => {
            Err(RunStop::Expired
                .into_error(String::from("the hook stopped at the declared lifetime")))
        }
        crate::sync::WrapperOutcome::WrapperFailed => Err(RunError::WrapperFailed {
            message: String::from(super::error::WRAPPER_FAILED_REASON),
        }),
        // A hook that exits non-zero has not done its job: its output may be a
        // partial probe or no probe at all, and a benchmark must not record a
        // measurement the hook did not make.
        crate::sync::WrapperOutcome::WorkloadFinished if output.exit_code == Some(0) => {
            Ok(Some(output.stdout))
        }
        crate::sync::WrapperOutcome::WorkloadFinished => {
            let status = output
                .exit_code
                .map_or_else(|| String::from("unknown"), |code| code.to_string());
            let err = SyncError::CommandFailure {
                program: program.to_owned(),
                status: output.exit_code,
                status_text: status,
                stderr: output.stderr,
            };
            Err(RunError::Remote {
                message: err.to_string(),
                source: err,
            })
        }
    }
}

/// Classifies a hook run that failed before producing output.
pub(super) fn classify_hook_failure<E: std::error::Error + 'static>(
    err: SyncError,
) -> Result<Option<String>, RunError<E>> {
    if matches!(&err, SyncError::DeadlineExceeded { .. }) {
        Err(RunStop::Expired.into_error(err.to_string()))
    } else {
        Err(RunError::Remote {
            message: err.to_string(),
            source: err,
        })
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for the shared run helpers.

    use super::*;
    use crate::cancel::{CancelHandle, Signal};

    #[test]
    fn check_cancelled_reports_a_signalled_cancellation() {
        let (handle, cancellation) = CancelHandle::channel(crate::sync::kill_active_children);
        handle.cancel(Signal::Interrupt);

        let result: Result<(), StepFailure<std::io::Error>> = check_cancelled(&cancellation);

        assert!(matches!(result, Err(StepFailure::Cancelled)));
    }
}
