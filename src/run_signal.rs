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

use tokio::task::JoinHandle;

use crate::run_control::{RunControl, StopReason};

/// A signal the supervisor can receive.
#[cfg(any(unix, test))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SignalEvent {
    /// `SIGINT`.
    Interrupt,
    /// `SIGTERM`.
    Terminate,
}

#[cfg(any(unix, test))]
impl SignalEvent {
    /// Returns the stop reason this signal records on first delivery.
    ///
    /// # Returns
    ///
    /// [`StopReason::Interrupted`] for `SIGINT`, or
    /// [`StopReason::Terminated`] for `SIGTERM`.
    #[must_use]
    pub const fn stop_reason(self) -> StopReason {
        match self {
            Self::Interrupt => StopReason::Interrupted,
            Self::Terminate => StopReason::Terminated,
        }
    }
}

/// What the supervisor decided to do for one signal.
#[cfg(any(unix, test))]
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
///
/// # Parameters
///
/// - `control`: shared run control where the signal is recorded.
/// - `event`: signal delivery being handled.
///
/// # Returns
///
/// [`SupervisorAction::Record`] for the first delivery, or
/// [`SupervisorAction::ForceExit`] for a repeated one.
#[cfg(any(unix, test))]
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
    ///
    /// `None` on platforms where the supervisor is a no-op, so `mriya run`
    /// still executes without signal supervision rather than refusing to
    /// start.
    task: Option<JoinHandle<()>>,
}

impl SignalSupervisor {
    /// Stops listening without forcing an exit.
    ///
    /// Aborting the task stops the listener and releases its `Signal`
    /// streams, so a later signal cannot force an exit after the process has
    /// decided its status. Tokio keeps the process-wide `SIGINT` and `SIGTERM`
    /// handlers installed after a `Signal` is dropped: a later signal is
    /// captured with no listener and does not take its default action. The
    /// only caller returns to `main`, which calls `std::process::exit` straight
    /// after; a future caller keeping the process alive after `stop()` would
    /// silently ignore `Ctrl+C` and `SIGTERM` until default dispositions are
    /// restored by a separate design change.
    pub fn stop(self) {
        if let Some(task) = self.task {
            task.abort();
        }
    }

    /// Waits for the supervisor task to finish.
    ///
    /// The supervisor loops until aborted or until the runtime shuts down, so
    /// an ordinary wait runs until one of those happens.
    pub async fn wait(self) {
        if let Some(task) = self.task {
            let _joined = task.await;
        }
    }
}

/// Registers `SIGINT` and `SIGTERM` and starts the supervisor task.
///
/// Registration happens synchronously before this function returns, so a
/// caller can register before its first allocation request. The task records
/// the first signal on `control`, and on a second signal stops the active
/// process group, writes `summary` to standard error, and exits with the
/// first stop status.
///
/// # Parameters
///
/// - `control`: shared run control the supervisor records stops on.
/// - `report`: callback receiving the forced-exit summary before exit.
///
/// # Returns
///
/// A handle to the running supervisor task. On non-Unix platforms this is a
/// no-op handle because signal handling is Unix-specific.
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
        Ok(SignalSupervisor { task: None })
    }
}

/// Registers the Unix signal streams and spawns the supervisor task.
#[cfg(unix)]
fn spawn_unix_supervisor<R>(control: RunControl, mut report: R) -> std::io::Result<SignalSupervisor>
where
    R: FnMut(&str) + Send + 'static,
{
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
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
    Ok(SignalSupervisor { task: Some(task) })
}

/// Formats the forced-exit diagnostic without writing it.
///
/// Kept public so tests and callers can assert the exact wording without
/// capturing the process streams.
///
/// # Parameters
///
/// - `first`: first stop reason, which decides the status line.
/// - `control`: run control supplying the diagnostic inventory.
///
/// # Returns
///
/// The complete forced-exit diagnostic text.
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
///
/// # Parameters
///
/// - `summary`: diagnostic text written to standard error.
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

#[cfg(test)]
mod supervisor_tests {
    //! Tests for supervisor lifecycle, reporting, and registration.

    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use super::*;

    #[test]
    fn a_no_op_handle_stops_and_waits_without_a_task() {
        let supervisor = SignalSupervisor { task: None };
        supervisor.stop();
    }

    #[tokio::test]
    async fn a_no_op_handle_waits_and_returns() {
        let supervisor = SignalSupervisor { task: None };
        supervisor.wait().await;
    }

    #[tokio::test]
    async fn stopping_a_running_supervisor_aborts_its_task() {
        let supervisor = SignalSupervisor {
            task: Some(tokio::spawn(std::future::pending::<()>())),
        };
        supervisor.stop();
    }

    #[tokio::test]
    async fn waiting_for_a_running_supervisor_joins_its_task() {
        let supervisor = SignalSupervisor {
            task: Some(tokio::spawn(async {})),
        };
        supervisor.wait().await;
    }

    #[tokio::test]
    async fn spawning_a_supervisor_registers_handlers_and_can_stop() {
        let control = RunControl::new();
        let reported = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&reported);
        let supervisor = spawn_signal_supervisor(control, move |_summary| {
            let _ = counter.fetch_add(1, Ordering::SeqCst);
        })
        .expect("signal handlers should register");
        supervisor.stop();
        assert_eq!(reported.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn reporting_a_forced_exit_summary_writes_without_panicking() {
        report_forced_exit("mriya run: second signal received\n");
    }
}
