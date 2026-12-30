//! Shell-facing exit statuses for stop reasons.
//!
//! The numeric codes (130 for `SIGINT`, 143 for `SIGTERM`, 124 for a timeout)
//! are a convention of the command-line adapter, not part of what a stop
//! means to the workflow. Keeping the mapping here lets the domain carry
//! [`StopReason`] alone while the CLI, the
//! signal supervisor and the scripted tests share one table.

use crate::run_control::StopReason;

/// Returns the shell-compatible exit status for `reason`.
///
/// Interrupted runs use 130, terminated runs 143, and timeouts 124, the
/// conventional values a shell reports for a command stopped this way.
///
/// # Parameters
///
/// - `reason`: the stop reason recorded on the run control.
///
/// # Returns
///
/// The process exit status for the stop.
///
/// # Examples
///
/// ```rust
/// use mriya::{exit_status::stop_exit_status, run_control::StopReason};
/// assert_eq!(stop_exit_status(StopReason::Interrupted), 130);
/// assert_eq!(stop_exit_status(StopReason::Terminated), 143);
/// assert_eq!(stop_exit_status(StopReason::TimedOut), 124);
/// ```
#[must_use]
pub const fn stop_exit_status(reason: StopReason) -> i32 {
    match reason {
        StopReason::Interrupted => 130,
        StopReason::Terminated => 143,
        StopReason::TimedOut => 124,
    }
}
