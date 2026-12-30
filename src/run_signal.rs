//! SIGINT and SIGTERM supervision for `mriya run`.
//!
//! The supervisor is started before the first allocation request. The first
//! signal records the stop reason on the shared [`RunControl`] and lets the
//! run reach teardown. A second signal makes one bounded attempt to stop the
//! active local process group, prints the first stop reason and known
//! residual resources, and exits with the first stop status. Teardown is not
//! cancelled by the first signal; a second signal during teardown may force
//! the process to exit.

use std::{io::Write as _, sync::mpsc, thread, time::Duration};

/// Fixed limit for the best-effort forced-exit diagnostic write.
///
/// The supervisor must exit with the first stop status even when another
/// thread holds the stderr lock on a full pipe, so the diagnostic is written
/// on a helper thread and never waited on past this limit.
const FORCED_EXIT_REPORT_LIMIT: Duration = Duration::from_millis(250);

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
        status: crate::exit_status::stop_exit_status(first),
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

    /// Returns whether this handle owns a running supervisor task.
    ///
    /// # Returns
    ///
    /// `true` when a Unix supervisor task was spawned.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn is_running(&self) -> bool { self.task.is_some() }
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
    spawn_signal_supervisor_with_exit(control, report, |status| std::process::exit(status))
}

/// Registers the signal streams and spawns a supervisor that delegates the
/// forced-exit decision to `exit`.
///
/// `exit` performs the process termination: the CLI passes
/// [`std::process::exit`], while tests pass a recorder so a repeated real
/// signal can be observed without ending the test process.
///
/// # Parameters
///
/// - `control`: shared run control the supervisor records stops on.
/// - `report`: callback receiving the forced-exit summary before exit.
/// - `exit`: callback that ends the process with the first stop status.
///
/// # Returns
///
/// A handle to the running supervisor task, or a no-op handle off Unix.
///
/// # Errors
///
/// Returns an error when the process cannot register a Unix signal handler.
#[cfg(any(unix, test))]
pub fn spawn_signal_supervisor_with_exit<R, X>(
    control: RunControl,
    report: R,
    exit: X,
) -> std::io::Result<SignalSupervisor>
where
    R: FnMut(&str) + Send + 'static,
    X: Fn(i32) + Send + 'static,
{
    #[cfg(unix)]
    {
        spawn_unix_supervisor(control, report, exit)
    }
    #[cfg(not(unix))]
    {
        let _ = (control, report, exit);
        Ok(SignalSupervisor { task: None })
    }
}

/// Registers the Unix signal streams and spawns the supervisor task.
#[cfg(unix)]
fn spawn_unix_supervisor<R, X>(
    control: RunControl,
    mut report: R,
    exit: X,
) -> std::io::Result<SignalSupervisor>
where
    R: FnMut(&str) + Send + 'static,
    X: Fn(i32) + Send + 'static,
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
                    exit(status);
                    break;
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
    crate::presentation::stop::render_forced_exit(first, &control.diagnostic_snapshot())
}

/// Reports `summary` to standard error with a fixed time limit.
///
/// The write runs on a helper thread so a forwarding thread holding the stderr
/// lock on a stalled pipe cannot stop the supervisor from exiting. The call
/// returns once the write finishes or the fixed limit passes, whichever comes
/// first; the supervisor then exits with the first stop status regardless of
/// whether the diagnostic was written.
///
/// # Parameters
///
/// - `summary`: diagnostic text written to standard error.
pub fn report_forced_exit(summary: &str) {
    let message = summary.to_owned();
    let (sender, receiver) = mpsc::channel();
    let _spawned = thread::Builder::new()
        .name(String::from("mriya-forced-exit"))
        .spawn(move || {
            let mut stderr = std::io::stderr().lock();
            let _written = stderr.write_all(message.as_bytes());
            let _flushed = stderr.flush();
            let _sent = sender.send(());
        });
    let _waited = receiver.recv_timeout(FORCED_EXIT_REPORT_LIMIT);
}

#[cfg(test)]
#[path = "run_signal_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "run_signal_supervisor_tests.rs"]
mod supervisor_tests;
