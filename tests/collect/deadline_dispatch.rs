//! Shared deadline wrapper for collection test doubles.

use std::ffi::OsString;

use mriya::sync::{CommandOutput, SyncError};

/// Runs `dispatch` and reports a deadline that has passed by the time it
/// returns.
///
/// Test doubles that answer commands synchronously use this to model a bounded
/// runner: the command itself completes, then a deadline already in the past
/// is reported as `SyncError::DeadlineExceeded` so bounded callers observe the
/// same error shape as a real stopped child.
pub(super) fn run_before(
    program: &str,
    args: &[OsString],
    deadline: std::time::Instant,
    dispatch: impl FnOnce(&str, &[OsString]) -> Result<CommandOutput, SyncError>,
) -> Result<CommandOutput, SyncError> {
    let output = dispatch(program, args)?;
    if std::time::Instant::now() >= deadline {
        return Err(SyncError::DeadlineExceeded {
            program: program.to_owned(),
            stop_note: String::new(),
        });
    }
    Ok(output)
}
