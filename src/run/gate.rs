//! The lifecycle gate: declared lifetime and cancellation signals.
//!
//! A run has two independent reasons to stop early. Its declared lifetime can
//! expire, or the operator can send an interrupt. Both are checked between
//! lifecycle steps rather than from inside a blocking provider call, so the
//! instance is always torn down by the normal path. Individual remote commands
//! are additionally bounded in the guest by `timeout`, which the syncer
//! applies from the same deadline.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use super::RunError;
use crate::provenance::RunStatus;

/// A cancellation flag shared by the signal listeners and the orchestrator.
#[derive(Clone, Debug, Default)]
pub struct Cancellation {
    /// Set once a termination signal arrives.
    cancelled: Arc<AtomicBool>,
}

impl Cancellation {
    /// Creates an unset flag.
    #[must_use]
    pub fn new() -> Self { Self::default() }

    /// Marks the run as cancelled.
    pub fn cancel(&self) { self.cancelled.store(true, Ordering::SeqCst); }

    /// Returns whether cancellation was requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool { self.cancelled.load(Ordering::SeqCst) }

    /// Spawns listeners for `Ctrl-C` and `SIGTERM` that set this flag.
    ///
    /// The listeners are detached: they only set a flag, so their lifetime
    /// cannot change the run's outcome. On a platform without Unix signals the
    /// terminate listener never resolves, and `Ctrl-C` remains the signal that
    /// works.
    pub fn install_signal_handlers(&self) {
        let cancellation = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                () = terminate_signal() => {}
            }
            cancellation.cancel();
            // A second interrupt must be able to end a step that is blocked
            // in the parent process; the gate itself is only read between
            // lifecycle steps.
            tokio::select! {
                _ = tokio::signal::ctrl_c() => std::process::exit(130),
                () = terminate_signal() => std::process::exit(143),
            }
        });
    }
}

/// Waits for `SIGTERM` on Unix.
#[cfg(unix)]
async fn terminate_signal() {
    use tokio::signal::unix::{SignalKind, signal};

    match signal(SignalKind::terminate()) {
        Ok(mut stream) => {
            let _signal = stream.recv().await;
        }
        Err(_) => std::future::pending::<()>().await,
    }
}

/// Never resolves where Unix signals are unavailable.
#[cfg(not(unix))]
async fn terminate_signal() { std::future::pending::<()>().await }

/// Why a run stopped before finishing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunStop {
    /// A termination signal was received.
    Interrupted,
    /// The declared lifetime expired.
    Expired,
}

impl RunStop {
    /// Returns the manifest status this stop records.
    #[must_use]
    pub const fn status(self) -> RunStatus {
        match self {
            Self::Interrupted => RunStatus::Interrupted,
            Self::Expired => RunStatus::Expired,
        }
    }

    /// Builds a human-readable message naming the step that was stopped.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::run::RunStop;
    ///
    /// assert!(RunStop::Expired.message("before sync").contains("expired"));
    /// ```
    #[must_use]
    pub fn message(self, step: &str) -> String {
        match self {
            Self::Interrupted => format!("interrupted by a termination signal {step}"),
            Self::Expired => format!("the declared lifetime expired {step}"),
        }
    }

    /// Converts the stop into the matching run error.
    #[must_use]
    pub const fn into_error<E: std::error::Error + 'static>(self, message: String) -> RunError<E> {
        match self {
            Self::Interrupted => RunError::Interrupted { message },
            Self::Expired => RunError::Expired { message },
        }
    }
}

/// The deadline and cancellation state shared by one run.
#[derive(Clone, Debug, Default)]
pub struct RunGate {
    /// Absolute time by which the run must finish.
    deadline: Option<Instant>,
    /// Termination signal state, when listeners were installed.
    cancellation: Option<Cancellation>,
}

impl RunGate {
    /// Creates a gate from an optional deadline and cancellation flag.
    #[must_use]
    pub const fn new(deadline: Option<Instant>, cancellation: Option<Cancellation>) -> Self {
        Self {
            deadline,
            cancellation,
        }
    }

    /// Returns the gate's deadline, when one was declared.
    #[must_use]
    pub const fn deadline(&self) -> Option<Instant> { self.deadline }

    /// Returns whether cancellation was requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancellation
            .as_ref()
            .is_some_and(Cancellation::is_cancelled)
    }

    /// Returns why the run should stop now, if it should.
    ///
    /// Cancellation takes precedence over expiry so an operator's interrupt is
    /// reported as an interrupt rather than as an expiry that happened to be
    /// close.
    #[must_use]
    pub fn stop(&self) -> Option<RunStop> {
        if self.is_cancelled() {
            return Some(RunStop::Interrupted);
        }
        if self.deadline.is_some_and(|limit| Instant::now() >= limit) {
            return Some(RunStop::Expired);
        }
        None
    }
}
