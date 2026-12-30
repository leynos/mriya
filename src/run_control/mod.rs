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
        PoisonError,
        atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use tokio::sync::watch;

mod inventory;
mod stop_reason;
#[cfg(test)]
mod tests;

pub use inventory::KnownResource;
use inventory::RunInventory;
pub use stop_reason::StopReason;

/// Mutable state shared by every [`RunControl`] clone.
struct Inner {
    /// First recorded stop reason, encoded as a [`StopReason::code`].
    stop: AtomicU8,
    /// Number of SIGINT/SIGTERM deliveries observed so far.
    signals: AtomicU32,
    /// Absolute deadline for the whole run, when one is configured.
    deadline: Option<Instant>,
    /// Broadcasts the first stop reason to asynchronous waiters.
    notify: watch::Sender<Option<StopReason>>,
    /// Registration id of the currently running local child, if any.
    ///
    /// The id names a registry entry that owns the spawn-time leader pin, so a
    /// repeated signal terminates through that pin rather than a reusable
    /// numeric process-group ID. Zero means no active child.
    active_child: AtomicU64,
    /// Run tag, project, zone, and known resources for diagnostics.
    inventory: Mutex<RunInventory>,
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
            .field("deadline", &self.inner.deadline)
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

    /// Builds the shared state around an optional deadline.
    fn with_optional_deadline(deadline: Option<Instant>) -> Self {
        let (notify, _receiver) = watch::channel(None);
        Self {
            inner: Arc::new(Inner {
                stop: AtomicU8::new(0),
                signals: AtomicU32::new(0),
                deadline,
                notify,
                active_child: AtomicU64::new(0),
                inventory: Mutex::new(RunInventory::default()),
            }),
        }
    }

    /// Returns the configured absolute run deadline, when one exists.
    ///
    /// # Returns
    ///
    /// The configured deadline, or `None` when the run has no time budget.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> { self.inner.deadline }

    /// Returns the time left before the run deadline, saturating at zero.
    ///
    /// # Returns
    ///
    /// The remaining duration, or `None` when no deadline is configured.
    #[must_use]
    pub fn remaining(&self) -> Option<Duration> {
        self.inner.deadline.map(|deadline| {
            deadline
                .checked_duration_since(Instant::now())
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
    pub fn record_signal(&self) -> u32 { self.inner.signals.fetch_add(1, Ordering::AcqRel) + 1 }

    /// Returns the number of signals delivered so far.
    ///
    /// # Returns
    ///
    /// The total number of signals recorded.
    #[must_use]
    pub fn signal_count(&self) -> u32 { self.inner.signals.load(Ordering::Acquire) }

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
                .compare_exchange(0, code, Ordering::AcqRel, Ordering::Acquire)
        {
            let _sent = self.inner.notify.send_replace(Some(reason));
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
        StopReason::from_code(self.inner.stop.load(Ordering::Acquire))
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
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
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
        let mut receiver = self.inner.notify.subscribe();
        loop {
            if let Some(reason) = self.poll_stop() {
                return reason;
            }
            let changed = receiver.changed();
            if let Some(deadline) = self.inner.deadline {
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

    /// Records the run tag, project, and zone for forced-exit diagnostics.
    ///
    /// # Parameters
    ///
    /// - `run_tag`: production run tag or test correlation tag.
    /// - `project_id`: provider project identifier.
    /// - `zone`: availability zone.
    pub fn set_run_context(
        &self,
        run_tag: impl Into<String>,
        project_id: impl Into<String>,
        zone: impl Into<String>,
    ) {
        self.inventory_mut().set_context(run_tag, project_id, zone);
    }

    /// Records a provider resource identifier as soon as it is known.
    ///
    /// # Parameters
    ///
    /// - `kind`: short resource kind such as `instance` or `volume`.
    /// - `id`: provider identifier.
    pub fn record_resource(&self, kind: impl Into<String>, id: impl Into<String>) {
        self.inventory_mut().record_resource(kind, id);
    }

    /// Returns every resource identifier recorded so far.
    ///
    /// # Returns
    ///
    /// A snapshot of the known resources, in first-seen order.
    #[must_use]
    pub fn known_resources(&self) -> Vec<KnownResource> { self.inventory().known_resources() }

    /// Returns the production run tag, when one was recorded.
    ///
    /// # Returns
    ///
    /// The recorded run tag, if a context was installed.
    #[must_use]
    pub fn run_tag(&self) -> Option<String> { self.inventory().run_tag() }

    /// Renders the diagnostic summary printed on a forced exit.
    ///
    /// The summary names the first stop reason, the run tag, project, zone,
    /// and every known resource identifier. It never contains credentials.
    ///
    /// # Returns
    ///
    /// The diagnostic text without credentials.
    #[must_use]
    pub fn diagnostic_summary(&self) -> String {
        let reason = self.stop_reason().map_or_else(
            || String::from("none"),
            |reason| reason.description().to_owned(),
        );
        self.inventory().diagnostic_summary(&reason)
    }

    /// Returns a snapshot of the inventory.
    fn inventory(&self) -> std::sync::MutexGuard<'_, RunInventory> {
        self.inner
            .inventory
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns a mutable snapshot of the inventory.
    fn inventory_mut(&self) -> std::sync::MutexGuard<'_, RunInventory> { self.inventory() }

    /// Registers a pinned child registration as the active local command.
    ///
    /// The registry entry identified by `id` owns the spawn-time leader pin,
    /// so a repeated signal terminates the child and its process group via
    /// that pin and never falls back to a numeric process-group ID.
    ///
    /// # Parameters
    ///
    /// - `id`: registration identifier returned when the child was registered.
    pub fn register_active_group(&self, id: u64) {
        self.inner.active_child.store(id, Ordering::Release);
    }

    /// Reports whether an active local child registration is published.
    ///
    /// # Returns
    ///
    /// `true` when a registered child is currently the active local group.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn has_active_group(&self) -> bool {
        self.inner.active_child.load(Ordering::Acquire) != 0
    }

    /// Clears the active registration when it is still `id`.
    ///
    /// Call this in the same step that reaps the registered leader and
    /// releases the registration, so a stale id is never signalled after the
    /// registration is gone.
    ///
    /// # Parameters
    ///
    /// - `id`: registration identifier that has been reaped and released.
    pub fn clear_active_group(&self, id: u64) {
        let _swapped =
            self.inner
                .active_child
                .compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire);
    }

    /// Makes one bounded attempt to stop the active local child through its
    /// spawn-time pin.
    ///
    /// # Returns
    ///
    /// `true` when an active registration was present and terminated through
    /// the pin, `false` when no child is registered or the registry refused
    /// because the child carried no pin.
    #[must_use]
    pub fn stop_active_group(&self) -> bool {
        let id = self.inner.active_child.load(Ordering::Acquire);
        id != 0 && crate::sync::registry::terminate_pinned_child(id)
    }
}
