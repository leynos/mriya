//! Small helpers shared by the run steps.

use super::StepFailure;
use crate::cancel::Cancellation;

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
