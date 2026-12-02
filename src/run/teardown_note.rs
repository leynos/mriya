//! Reporting a raw teardown failure to the operator.

use super::RunError;
use crate::{provenance::RunStatus, sync::RemoteCommandOutput};

/// Reports a raw teardown failure to standard error.
///
/// The manifest records only a fixed note, so this is the operator's only
/// view of why the instance may remain.
pub(super) fn report_teardown_failure<E: std::fmt::Display>(error: &E) {
    use std::io::Write as _;

    drop(writeln!(
        std::io::stderr(),
        "mriya: instance teardown failed: {error}"
    ));
}

/// Names both the wrapper outcome and a failed teardown.
///
/// A successful workload leaves the teardown as the only failure worth
/// reporting. Any other outcome keeps the wrapper's result in the error,
/// so a deadline stop stays an expiry and a wrapper failure stays a
/// wrapper failure.
pub(super) fn teardown_failure_error<E>(
    err: RunError<E>,
    output: &RemoteCommandOutput,
) -> RunError<E>
where
    E: std::error::Error + 'static,
{
    let note = String::from(crate::run::error::TEARDOWN_FAILED_NOTE);
    match output.wrapper {
        crate::sync::WrapperOutcome::WorkloadFinished if output.exit_code == Some(0) => err,
        crate::sync::WrapperOutcome::WorkloadFinished => RunError::TeardownAfterWorkload {
            exit_code: output.exit_code.unwrap_or(1),
            message: note,
        },
        crate::sync::WrapperOutcome::DeadlineExceeded => RunError::TeardownAfterWrapper {
            reason: String::from("the workload stopped at the declared lifetime"),
            status: RunStatus::Expired,
            message: note,
        },
        crate::sync::WrapperOutcome::WrapperFailed => RunError::TeardownAfterWrapper {
            reason: String::from(crate::run::error::WRAPPER_FAILED_REASON),
            status: RunStatus::Failed,
            message: note,
        },
    }
}
