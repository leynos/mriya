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
        atomic::{AtomicU8, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use tokio::sync::watch;

mod inventory;
#[cfg(test)]
mod tests;

pub use inventory::KnownResource;
use inventory::RunInventory;

/// Why a run stopped before the workload completed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopReason {
    /// The process received `SIGINT`.
    Interrupted,
    /// The process received `SIGTERM`.
    Terminated,
    /// The run's finite time budget expired.
    TimedOut,
}

impl StopReason {
    /// Returns the shell-compatible exit status for this stop reason.
    ///
    /// Interrupted runs use 130, terminated runs 143, and timeouts 124, the
    /// conventional values a shell reports for a command stopped this way.
    #[must_use]
    pub const fn exit_status(self) -> i32 {
        match self {
            Self::Interrupted => 130,
            Self::Terminated => 143,
            Self::TimedOut => 124,
        }
    }

    /// Returns the short label used in infrastructure diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Interrupted => "SIGINT",
            Self::Terminated => "SIGTERM",
            Self::TimedOut => "timeout",
        }
    }

    /// Returns a human-readable description of the stop.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Interrupted => "interrupted by SIGINT",
            Self::Terminated => "terminated by SIGTERM",
            Self::TimedOut => "run timeout reached",
        }
    }

    /// Returns the numeric encoding used inside the shared atomic.
    const fn code(self) -> u8 {
        match self {
            Self::Interrupted => 1,
            Self::Terminated => 2,
            Self::TimedOut => 3,
        }
    }

    /// Decodes a value written by [`StopReason::code`].
    const fn from_code(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Interrupted),
            2 => Some(Self::Terminated),
            3 => Some(Self::TimedOut),
            _ => None,
        }
    }
}

impl fmt::Display for StopReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.description())
    }
}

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
    /// Process-group ID of the currently running local child, if any.
    active_group: AtomicU32,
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
    #[must_use]
    pub fn new() -> Self { Self::with_optional_deadline(None) }

    /// Creates a control whose run budget expires at `deadline`.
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
                active_group: AtomicU32::new(0),
                inventory: Mutex::new(RunInventory::default()),
            }),
        }
    }

    /// Returns the configured absolute run deadline, when one exists.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> { self.inner.deadline }

    /// Returns the time left before the run deadline, saturating at zero.
    #[must_use]
    pub fn remaining(&self) -> Option<Duration> {
        self.inner.deadline.map(|deadline| {
            deadline
                .checked_duration_since(Instant::now())
                .unwrap_or(Duration::ZERO)
        })
    }

    /// Returns whether a stop has already been requested.
    #[must_use]
    pub fn is_stopped(&self) -> bool { self.stop_reason().is_some() }

    /// Records one delivered signal and returns its one-based delivery count.
    ///
    /// Signals are counted independently of the first stop reason, so a
    /// timeout recorded before the first signal does not turn that signal into
    /// a repeated one.
    #[must_use]
    pub fn record_signal(&self) -> u32 { self.inner.signals.fetch_add(1, Ordering::AcqRel) + 1 }

    /// Returns the number of signals delivered so far.
    #[must_use]
    pub fn signal_count(&self) -> u32 { self.inner.signals.load(Ordering::Acquire) }

    /// Records `reason` as the first stop reason if none was recorded yet.
    ///
    /// Returns the first recorded reason, which may be `reason` or the reason
    /// recorded earlier. Repeated calls never replace the first reason.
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
    #[must_use]
    pub fn stop_reason(&self) -> Option<StopReason> {
        StopReason::from_code(self.inner.stop.load(Ordering::Acquire))
    }

    /// Returns the stop reason, recording a timeout if the deadline has passed.
    ///
    /// This is the synchronous check used by the process runner and by phase
    /// boundaries. A timeout is recorded once, so a later signal cannot replace
    /// the reason that actually stopped the run.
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
    /// Returns the first recorded stop reason. The future is cancellation-safe:
    /// dropping it does not lose a stop notification because the watch channel
    /// retains the latest value.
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
    pub fn set_run_context(
        &self,
        run_tag: impl Into<String>,
        project_id: impl Into<String>,
        zone: impl Into<String>,
    ) {
        self.inventory_mut().set_context(run_tag, project_id, zone);
    }

    /// Records a provider resource identifier as soon as it is known.
    pub fn record_resource(&self, kind: impl Into<String>, id: impl Into<String>) {
        self.inventory_mut().record_resource(kind, id);
    }

    /// Returns every resource identifier recorded so far.
    #[must_use]
    pub fn known_resources(&self) -> Vec<KnownResource> { self.inventory().known_resources() }

    /// Returns the production run tag, when one was recorded.
    #[must_use]
    pub fn run_tag(&self) -> Option<String> { self.inventory().run_tag() }

    /// Renders the diagnostic summary printed on a forced exit.
    ///
    /// The summary names the first stop reason, the run tag, project, zone,
    /// and every known resource identifier. It never contains credentials.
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

    /// Registers `pgid` as the active local child process group.
    pub fn register_active_group(&self, pgid: u32) {
        self.inner.active_group.store(pgid, Ordering::Release);
    }

    /// Clears the active group when it is still `pgid`.
    pub fn clear_active_group(&self, pgid: u32) {
        let _swapped =
            self.inner
                .active_group
                .compare_exchange(pgid, 0, Ordering::AcqRel, Ordering::Acquire);
    }

    /// Makes one bounded attempt to stop the active local process group.
    ///
    /// Returns `true` when a group was signalled. On non-Unix targets no
    /// process group exists, so this returns `false`.
    #[must_use]
    pub fn stop_active_group(&self) -> bool {
        let pgid = self.inner.active_group.load(Ordering::Acquire);
        stop_group(pgid)
    }
}

/// Sends a non-fatal stop request to the process group `pgid`.
#[cfg(unix)]
fn stop_group(pgid: u32) -> bool {
    use mriya_process_group::{SignallableGroup, send_group_kill};

    let Some(group) = SignallableGroup::new(pgid) else {
        return false;
    };
    send_group_kill(group).is_ok()
}

#[cfg(not(unix))]
const fn stop_group(_pgid: u32) -> bool { false }
