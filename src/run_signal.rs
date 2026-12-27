//! SIGINT and SIGTERM supervision for `mriya run`.
//!
//! The supervisor is started before the first allocation request. The first
//! signal records the stop reason on the shared [`RunControl`] and lets the
//! run reach teardown. A second signal makes one bounded attempt to stop the
//! active local process group, prints the first stop reason and known
//! residual resources, and exits with the first stop status. Teardown is not
//! cancelled by the first signal; a second signal during teardown may force
//! the process to exit.

use std::{fmt::Write as _, io::Write as _};

#[cfg(unix)]
use tokio::signal::unix::SignalKind;
use tokio::task::JoinHandle;

use crate::run_control::{RunControl, StopReason};

/// A signal the supervisor can receive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SignalEvent {
    /// `SIGINT`.
    Interrupt,
    /// `SIGTERM`.
    Terminate,
}

impl SignalEvent {
    /// Returns the stop reason this signal records on first delivery.
    #[must_use]
    pub const fn stop_reason(self) -> StopReason {
        match self {
            Self::Interrupt => StopReason::Interrupted,
            Self::Terminate => StopReason::Terminated,
        }
    }
}

/// What the supervisor decided to do for one signal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SupervisorAction {
    /// The first signal was recorded; the run continues towards teardown.
    Record(StopReason),
    /// A repeated signal forces exit with the first stop reason's status.
    ForceExit {
        /// First stop reason, which decides the exit status.
        reason: StopReason,
        /// Diagnostic summary printed before exiting.
        summary: String,
        /// Exit status to use.
        status: i32,
    },
}

/// Handles one signal for `control`.
///
/// The first delivered signal records the reason and returns
/// [`SupervisorAction::Record`], even when a timeout has already recorded a
/// stop reason. A repeated signal attempts to stop the active process group,
/// then returns [`SupervisorAction::ForceExit`] carrying the first stop
/// reason's status and the diagnostic summary.
#[must_use]
pub fn handle_signal(control: &RunControl, event: SignalEvent) -> SupervisorAction {
    let reason = event.stop_reason();
    let delivery = control.record_signal();
    let first = control.request_stop(reason);
    if delivery == 1 {
        return SupervisorAction::Record(first);
    }

    let _signalled = control.stop_active_group();
    let summary = format_forced_exit(first, control);
    SupervisorAction::ForceExit {
        reason: first,
        summary,
        status: first.exit_status(),
    }
}

/// A handle to the running signal supervisor task.
pub struct SignalSupervisor {
    /// Background task that listens for Unix signals.
    task: JoinHandle<()>,
}

impl SignalSupervisor {
    /// Stops the supervisor without forcing an exit.
    ///
    /// Aborting the task releases the signal handlers when the last handle is
    /// dropped. A run that completes normally calls this so a later signal
    /// cannot force an exit after the process has decided its status.
    pub fn stop(self) { self.task.abort(); }

    /// Waits for the supervisor task to finish.
    pub async fn wait(self) { let _joined = self.task.await; }
}

/// Registers `SIGINT` and `SIGTERM` and starts the supervisor task.
///
/// Registration happens synchronously before this function returns, so a
/// caller can register before its first allocation request. The task records
/// the first signal on `control`, and on a second signal stops the active
/// process group, writes `summary` to standard error, and exits with the
/// first stop status.
///
/// # Errors
///
/// Returns an error when the process cannot register a Unix signal handler.
pub fn spawn_signal_supervisor<R>(
    control: RunControl,
    report: R,
) -> std::io::Result<SignalSupervisor>
where
    R: FnMut(&str) + Send + 'static,
{
    #[cfg(unix)]
    {
        spawn_unix_supervisor(control, report)
    }
    #[cfg(not(unix))]
    {
        let _ = (control, report);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "signal handling requires a Unix platform",
        ))
    }
}

/// Registers the Unix signal streams and spawns the supervisor task.
#[cfg(unix)]
fn spawn_unix_supervisor<R>(control: RunControl, mut report: R) -> std::io::Result<SignalSupervisor>
where
    R: FnMut(&str) + Send + 'static,
{
    let mut interrupt = tokio::signal::unix::signal(SignalKind::interrupt())?;
    let mut terminate = tokio::signal::unix::signal(SignalKind::terminate())?;
    let task = tokio::spawn(async move {
        loop {
            let event = tokio::select! {
                _ = interrupt.recv() => SignalEvent::Interrupt,
                _ = terminate.recv() => SignalEvent::Terminate,
            };
            match handle_signal(&control, event) {
                SupervisorAction::Record(_) => {}
                SupervisorAction::ForceExit {
                    summary, status, ..
                } => {
                    report(&summary);
                    std::process::exit(status);
                }
            }
        }
    });
    Ok(SignalSupervisor { task })
}

/// Formats the forced-exit diagnostic without writing it.
///
/// Kept public so tests and callers can assert the exact wording without
/// capturing the process streams.
#[must_use]
pub fn format_forced_exit(first: StopReason, control: &RunControl) -> String {
    let mut summary = String::new();
    let _written = write!(
        summary,
        "mriya run: second signal received; {}\n{}",
        first.description(),
        control.diagnostic_summary()
    );
    summary
}

/// Reports `summary` to standard error, ignoring a closed stream.
pub fn report_forced_exit(summary: &str) {
    let mut stderr = std::io::stderr().lock();
    let _written = stderr.write_all(summary.as_bytes());
    let _flushed = stderr.flush();
}

#[cfg(test)]
mod tests {
    //! Unit tests for the supervisor's first-signal and forced-exit rules.

    use super::*;

    /// A first signal records the stop reason without forcing an exit.
    #[test]
    fn first_signal_records_and_continues() {
        let control = RunControl::new();

        let action = handle_signal(&control, SignalEvent::Interrupt);

        assert_eq!(
            action,
            SupervisorAction::Record(StopReason::Interrupted),
            "the first signal must only record the reason"
        );
        assert_eq!(control.stop_reason(), Some(StopReason::Interrupted));
    }

    /// A second signal forces exit with the first stop reason's status.
    #[test]
    fn second_signal_forces_exit_with_the_first_status() {
        let control = RunControl::new();
        let _first = handle_signal(&control, SignalEvent::Terminate);

        let action = handle_signal(&control, SignalEvent::Interrupt);

        match action {
            SupervisorAction::ForceExit {
                reason,
                summary,
                status,
            } => {
                assert_eq!(reason, StopReason::Terminated);
                assert_eq!(status, 143);
                assert!(summary.contains("terminated by SIGTERM"), "{summary}");
            }
            other @ SupervisorAction::Record(_) => {
                panic!("expected a forced exit, got {other:?}")
            }
        }
    }

    /// The forced-exit summary names the first reason and inventory.
    #[test]
    fn forced_exit_summary_reports_the_first_reason_and_inventory() {
        let control = RunControl::new();
        control.set_run_context("mriya-run-1", "project", "zone");
        control.record_resource("instance", "srv-1");
        let _recorded = control.request_stop(StopReason::Terminated);

        let summary = format_forced_exit(StopReason::Terminated, &control);

        assert!(summary.contains("terminated by SIGTERM"), "{summary}");
        assert!(summary.contains("mriya-run-1"), "{summary}");
        assert!(summary.contains("instance srv-1"), "{summary}");
    }

    /// The forced-exit status is the first stop reason's status.
    #[test]
    fn forced_exit_uses_the_first_stop_status() {
        for (reason, expected) in [
            (StopReason::Interrupted, 130),
            (StopReason::Terminated, 143),
            (StopReason::TimedOut, 124),
        ] {
            assert_eq!(reason.exit_status(), expected);
        }
    }
}
