//! Small helpers shared by the run steps.

use super::StepFailure;
use crate::{cancel::Cancellation, sync::RemoteCommandOutput};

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

/// Describes a non-success remote status, including trimmed stderr when there
/// is any.
pub(super) fn remote_status_detail(output: &RemoteCommandOutput) -> String {
    let stderr = output.stderr.trim();
    match (output.exit_code, stderr.is_empty()) {
        (Some(code), true) => format!("remote command exited with status {code}"),
        (Some(code), false) => format!("remote command exited with status {code}: {stderr}"),
        (None, true) => String::from("remote command terminated without an exit status"),
        (None, false) => {
            format!("remote command terminated without an exit status: {stderr}")
        }
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for the shared run helpers.

    use rstest::rstest;

    use super::*;
    use crate::cancel::{CancelHandle, Signal};

    #[rstest]
    #[case(Some(0), "", "remote command exited with status 0")]
    #[case(Some(1), " boom\n", "remote command exited with status 1: boom")]
    #[case(None, "", "remote command terminated without an exit status")]
    #[case(
        None,
        " boom\n",
        "remote command terminated without an exit status: boom"
    )]
    fn remote_status_detail_describes_every_outcome(
        #[case] exit_code: Option<i32>,
        #[case] stderr: &str,
        #[case] expected: &str,
    ) {
        let output = RemoteCommandOutput {
            exit_code,
            stdout: String::new(),
            stderr: stderr.to_owned(),
        };
        assert_eq!(remote_status_detail(&output), expected);
    }

    #[test]
    fn check_cancelled_reports_a_signalled_cancellation() {
        let (handle, cancellation) = CancelHandle::channel(crate::sync::kill_active_children);
        handle.cancel(Signal::Interrupt);

        let result: Result<(), StepFailure<std::io::Error>> = check_cancelled(&cancellation);

        assert!(matches!(result, Err(StepFailure::Cancelled)));
    }
}
