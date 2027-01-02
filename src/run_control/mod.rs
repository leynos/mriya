//! Shared run budget, stop signal, and resource inventory.
//!
//! One [`RunControl`] is created before a run starts allocating and is shared
//! by the CLI signal supervisor, the orchestrator, the sync runner, and the
//! provider adapter. The first stop reason is recorded once and never
//! replaced; later signals and deadlines observe the same reason. The control
//! also tracks the active local process group so a second signal can stop it,
//! and keeps a small inventory of resources the run has learned about so a
//! forced exit can tell an operator what may still be billing.

use std::{
    fmt,
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use tokio::sync::watch;

mod active_child;
mod inventory;
mod inventory_api;
mod stop_reason;
#[cfg(test)]
mod tests;

use inventory::RunInventory;
pub use inventory::{DiagnosticSnapshot, KnownResource};
pub use stop_reason::StopReason;

/// First stop reason, signal count, deadline, and stop broadcast.
struct StopState {
    /// First recorded stop reason, encoded as a [`StopReason::code`].
    stop: AtomicU8,
    /// Number of SIGINT/SIGTERM deliveries observed so far.
    signals: AtomicU32,
    /// Absolute deadline for the whole run, when one is configured.
    deadline: Option<Instant>,
    /// Whether `deadline` was installed against a paused Tokio clock.
    ///
    /// `std` and Tokio instants drift apart on a paused runtime, so checks
    /// bound to a `StartPaused` test clock compare against
    /// [`tokio::time::Instant`] instead; production deadlines use the `std`
    /// clock.
    deadline_uses_tokio_clock: bool,
    /// Broadcasts the first stop reason to asynchronous waiters.
    notify: watch::Sender<Option<StopReason>>,
}

/// Registration id of the currently running local child, if any.
struct ActiveChild {
    /// The id names a registry entry that owns the spawn-time leader pin, so a
    /// repeated signal terminates through that pin rather than a reusable
    /// numeric process-group ID. Zero means no active child.
    id: AtomicU64,
}

/// Guarded diagnostic inventory for forced-exit reporting.
struct Inventory {
    /// Run tag, project, zone, and known resources.
    state: Mutex<RunInventory>,
}

/// Mutable state shared by every [`RunControl`] clone.
///
/// The stop clock, the active-child registration, and the diagnostic
/// inventory are separate values so each concern can evolve without widening
/// the others.
struct Inner {
    /// Stop reason, signal count, deadline, and broadcast.
    stop: StopState,
    /// Active local child registration used by repeated signals.
    active_child: ActiveChild,
    /// Resources known to the run for forced-exit diagnostics.
    inventory: Inventory,
}

/// Shared cancellation, deadline, and diagnostic state for one run.
#[derive(Clone)]
pub struct RunControl {
    /// Shared state.
    inner: Arc<Inner>,
}

impl fmt::Debug for RunControl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RunControl")
            .field("stop", &self.stop_reason())
            .field("deadline", &self.inner.stop.deadline)
            .finish_non_exhaustive()
    }
}

impl Default for RunControl {
    fn default() -> Self { Self::new() }
}

impl RunControl {
    /// Creates a control with no deadline that never stops on its own.
    ///
    /// # Returns
    ///
    /// A new control that records only explicit stops.
    #[must_use]
    pub fn new() -> Self { Self::with_optional_deadline(None) }

    /// Creates a control whose run budget expires at `deadline`.
    ///
    /// # Parameters
    ///
    /// - `deadline`: absolute instant at which the run records a timeout.
    ///
    /// # Returns
    ///
    /// A new control carrying that deadline.
    #[must_use]
    pub fn with_deadline(deadline: Instant) -> Self { Self::with_optional_deadline(Some(deadline)) }

    /// Creates a control whose budget expires at a Tokio-clock `deadline`.
    ///
    /// Use this when the deadline is measured on a Tokio runtime clock, such
    /// as a paused test runtime; a deadline created from [`Instant::now`]
    /// compares against the system clock and ignores Tokio's virtual time.
    ///
    /// # Parameters
    ///
    /// - `deadline`: absolute instant on the Tokio clock at which the run records a timeout.
    ///
    /// # Returns
    ///
    /// A new control carrying that deadline on the Tokio clock.
    #[must_use]
    pub fn with_tokio_deadline(deadline: tokio::time::Instant) -> Self {
        Self::build(Some(deadline.into_std()), true)
    }

    /// Builds the shared state around an optional deadline.
    fn with_optional_deadline(deadline: Option<Instant>) -> Self { Self::build(deadline, false) }

    /// Allocates one shared state with the given deadline clock.
    fn build(deadline: Option<Instant>, deadline_uses_tokio_clock: bool) -> Self {
        let (notify, _receiver) = watch::channel(None);
        Self {
            inner: Arc::new(Inner {
                stop: StopState {
                    stop: AtomicU8::new(0),
                    signals: AtomicU32::new(0),
                    deadline,
                    deadline_uses_tokio_clock,
                    notify,
                },
                active_child: ActiveChild {
                    id: AtomicU64::new(0),
                },
                inventory: Inventory {
                    state: Mutex::new(RunInventory::default()),
                },
            }),
        }
    }

    /// Returns the configured absolute run deadline, when one exists.
    ///
    /// # Returns
    ///
    /// The configured deadline, or `None` when the run has no time budget.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> { self.inner.stop.deadline }

    /// Returns the time left before the run deadline, saturating at zero.
    ///
    /// # Returns
    ///
    /// The remaining duration, or `None` when no deadline is configured.
    #[must_use]
    pub fn remaining(&self) -> Option<Duration> {
        self.inner.stop.deadline.map(|deadline| {
            deadline
                .checked_duration_since(self.now())
                .unwrap_or(Duration::ZERO)
        })
    }

    /// Returns whether a stop has already been requested.
    ///
    /// # Returns
    ///
    /// `true` once any stop reason has been recorded.
    #[must_use]
    pub fn is_stopped(&self) -> bool { self.stop_reason().is_some() }

    /// Records one delivered signal and returns its one-based delivery count.
    ///
    /// Signals are counted independently of the first stop reason, so a
    /// timeout recorded before the first signal does not turn that signal into
    /// a repeated one.
    ///
    /// # Returns
    ///
    /// The one-based delivery count including this signal.
    #[must_use]
    pub fn record_signal(&self) -> u32 {
        self.inner.stop.signals.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Returns the number of signals delivered so far.
    ///
    /// # Returns
    ///
    /// The total number of signals recorded.
    #[must_use]
    pub fn signal_count(&self) -> u32 { self.inner.stop.signals.load(Ordering::Acquire) }

    /// Records `reason` as the first stop reason if none was recorded yet.
    ///
    /// Repeated calls never replace the first reason.
    ///
    /// # Parameters
    ///
    /// - `reason`: stop reason to record when no stop exists yet.
    ///
    /// # Returns
    ///
    /// The first recorded reason, which may be `reason` or an earlier one.
    #[must_use]
    pub fn request_stop(&self, reason: StopReason) -> StopReason {
        let code = reason.code();
        if let Ok(_previous) =
            self.inner
                .stop
                .stop
                .compare_exchange(0, code, Ordering::AcqRel, Ordering::Acquire)
        {
            let _sent = self.inner.stop.notify.send_replace(Some(reason));
            return reason;
        }
        self.stop_reason().unwrap_or(reason)
    }

    /// Returns the recorded stop reason without checking the deadline.
    ///
    /// # Returns
    ///
    /// The recorded reason, or `None` before any stop.
    #[must_use]
    pub fn stop_reason(&self) -> Option<StopReason> {
        StopReason::from_code(self.inner.stop.stop.load(Ordering::Acquire))
    }

    /// Returns the stop reason, recording a timeout if the deadline has passed.
    ///
    /// This is the synchronous check used by the process runner and by phase
    /// boundaries. A timeout is recorded once, so a later signal cannot replace
    /// the reason that actually stopped the run.
    ///
    /// # Returns
    ///
    /// The recorded stop reason, or `None` while the run continues.
    #[must_use]
    pub fn poll_stop(&self) -> Option<StopReason> {
        if let Some(reason) = self.stop_reason() {
            return Some(reason);
        }
        if self
            .inner
            .stop
            .deadline
            .is_some_and(|deadline| self.now() >= deadline)
        {
            return Some(self.request_stop(StopReason::TimedOut));
        }
        None
    }

    /// Waits until a stop is requested or the run deadline passes.
    ///
    /// The future is cancellation-safe: dropping it does not lose a stop
    /// notification because the watch channel retains the latest value.
    ///
    /// # Returns
    ///
    /// The first recorded stop reason.
    #[must_use]
    pub async fn stopped(&self) -> StopReason {
        let mut receiver = self.inner.stop.notify.subscribe();
        loop {
            if let Some(reason) = self.poll_stop() {
                return reason;
            }
            let changed = receiver.changed();
            if let Some(deadline) = self.inner.stop.deadline {
                tokio::select! {
                    _changed = changed => {}
                    () = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
                        return self.request_stop(StopReason::TimedOut);
                    }
                }
            } else if changed.await.is_err() {
                // Every sender lives in `RunControl`; this branch is only
                // reachable if the last control was dropped while awaiting.
                return self.stop_reason().unwrap_or(StopReason::TimedOut);
            }
        }
    }

    /// Sleeps for `duration`, returning early with the stop reason if the run
    /// is stopped or its deadline passes first.
    ///
    /// # Parameters
    ///
    /// - `duration`: maximum pause length.
    ///
    /// # Returns
    ///
    /// The stop reason if the run stopped before `duration` elapsed.
    pub async fn sleep(&self, duration: Duration) -> Option<StopReason> {
        if let Some(reason) = self.poll_stop() {
            return Some(reason);
        }
        tokio::select! {
            () = tokio::time::sleep(duration) => self.poll_stop(),
            reason = self.stopped() => Some(reason),
        }
    }

    /// Returns the current instant on the clock that measures the deadline.
    fn now(&self) -> Instant {
        if self.inner.stop.deadline_uses_tokio_clock {
            Instant::from(tokio::time::Instant::now())
        } else {
            Instant::now()
        }
    }

    /// Returns the current instant on the Tokio clock.
    ///
    /// Async waits that already schedule with Tokio timers use this so a
    /// paused test runtime observes the same deadline.
    ///
    /// # Returns
    ///
    /// The current instant on the clock that measures this control's deadline.
    #[must_use]
    pub fn tokio_now(&self) -> tokio::time::Instant {
        if self.inner.stop.deadline_uses_tokio_clock {
            tokio::time::Instant::now()
        } else {
            tokio::time::Instant::from_std(Instant::now())
        }
    }

    /// Converts a stored deadline instant onto the Tokio clock.
    ///
    /// # Parameters
    ///
    /// - `deadline`: an instant previously returned by [`RunControl::deadline`].
    ///
    /// # Returns
    ///
    /// The same instant as a [`tokio::time::Instant`] on the measuring clock.
    #[must_use]
    pub fn clock_instant(&self, deadline: Instant) -> tokio::time::Instant {
        tokio::time::Instant::from_std(deadline)
    }
}
