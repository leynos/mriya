//! Bounded waiting for one child process.
//!
//! A waiter thread owns the child and polls it, so the completion time is
//! recorded independently of the caller's polling. Only that thread can tell
//! an unreaped child from a reaped one, and signalling a process group whose
//! leader has been reaped could reach an unrelated group that reused the ID.
//! The caller therefore asks the waiter to stop the child instead of
//! signalling from outside.

use std::{
    io,
    process::{Child, ExitStatus},
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use mriya_process_group::{SignallableGroup, send_group_kill};

use super::streaming::DEADLINE_POLL_INTERVAL;
use crate::sync::SyncError;

/// How long the caller waits for the waiter to confirm a stop request.
///
/// The bound keeps a child stuck in uninterruptible I/O from holding the call
/// open: the waiter keeps trying to reap it after the caller has returned.
const STOP_CONFIRMATION_GRACE: Duration = Duration::from_millis(100);

/// The cleanup note reported when no stop confirmation arrived in time.
///
/// The waiter may not have observed the request yet, so the diagnostic must
/// not present the stop as done; it says the stop was requested and that the
/// waiter is still working on it.
const UNCONFIRMED_STOP_NOTE: &str =
    " (the stop was requested but not confirmed; the command waiter keeps trying)";

/// The caller's request for the waiter to stop the child.
#[derive(Debug, Default)]
struct StopRequest {
    /// Set once the deadline has passed.
    stop: AtomicBool,
}

impl StopRequest {
    /// Asks the waiter to stop the child at its next observation.
    fn request(&self) { self.stop.store(true, Ordering::SeqCst); }

    /// Reports whether a stop has been requested.
    fn is_requested(&self) -> bool { self.stop.load(Ordering::SeqCst) }
}

/// What the waiter thread reports once the child has ended.
struct WaiterReport {
    /// The exit status, or why waiting failed.
    outcome: io::Result<ExitStatus>,
    /// Instant the waiter observed the child's completion.
    completed_at: Instant,
    /// The cleanup note a requested stop produced, when there was one.
    stop_note: Option<String>,
}

/// The child and bound one waiter observation applies to.
#[derive(Clone, Copy)]
struct WaitTarget<'a> {
    /// Shared flag the caller raises to request a stop.
    stop: &'a StopRequest,
    /// Absolute time by which the child must finish.
    deadline: Instant,
    /// Command name used in errors.
    program: &'a str,
}

/// Waits for `child`, stopping it once `deadline` passes.
///
/// The child is handed to a waiter thread, so its completion time is recorded
/// independently of this polling thread. On expiry the caller returns without
/// blocking on a process stuck in uninterruptible I/O; the waiter carries out
/// the stop and reaps the child afterwards.
pub(super) fn wait_bounded(
    child: Child,
    deadline: Instant,
    program: &str,
    group: Option<SignallableGroup>,
) -> Result<ExitStatus, SyncError> {
    let stop = Arc::new(StopRequest::default());
    let (receiver, completion) = spawn_waiter(child, group, Arc::clone(&stop));
    let target = WaitTarget {
        stop: &stop,
        deadline,
        program,
    };
    loop {
        if Instant::now() >= deadline {
            return drain_or_expire(&receiver, &completion, &target);
        }
        match next_waiter_event(&receiver, &target) {
            Some(WaiterEvent::Finished(status)) => return Ok(status),
            Some(WaiterEvent::FinishedLate) => {
                return Err(deadline_error(program, String::new()));
            }
            Some(WaiterEvent::Lost(error)) => return Err(error),
            None => {}
        }
    }
}

/// One observation from the waiter thread, or a poll tick with none.
enum WaiterEvent {
    /// The child finished before the deadline.
    Finished(ExitStatus),
    /// The child finished, but only after the deadline.
    FinishedLate,
    /// Waiting failed before a status was available.
    Lost(SyncError),
}

/// The instant the waiter observed the child's completion.
type CompletionSlot = Arc<Mutex<Option<Instant>>>;

/// Spawns the thread that owns `child` and reports when it ended.
///
/// The waiter polls rather than blocking in `wait`, so it can honour a stop
/// request. Only this thread decides to signal the group, because only it can
/// observe that the child is still unreaped. The completion instant is
/// published in shared state before the channel send, so the caller can tell
/// a timely completion from a late one even when delivery is delayed.
fn spawn_waiter(
    mut child: Child,
    group: Option<SignallableGroup>,
    stop: Arc<StopRequest>,
) -> (Receiver<WaiterReport>, CompletionSlot) {
    let (sender, receiver) = mpsc::channel();
    let completion = Arc::new(Mutex::new(None));
    let published = Arc::clone(&completion);
    thread::spawn(move || {
        let report = loop {
            if stop.is_requested() {
                break stopped_report(&mut child, group);
            }
            match child.try_wait() {
                Ok(Some(status)) => break completed_report(Ok(status)),
                Ok(None) => thread::sleep(DEADLINE_POLL_INTERVAL),
                Err(err) => break completed_report(Err(err)),
            }
        };
        publish_completion(&published, report.completed_at);
        // The caller stops listening after a deadline, so a closed channel is
        // expected rather than an error.
        drop(sender.send(report));
    });
    (receiver, completion)
}

/// Reports a completion the waiter observed without a stop request.
fn completed_report(outcome: io::Result<ExitStatus>) -> WaiterReport {
    WaiterReport {
        outcome,
        completed_at: Instant::now(),
        stop_note: None,
    }
}

/// Stops an unreaped child and reports its completion and cleanup note.
fn stopped_report(child: &mut Child, group: Option<SignallableGroup>) -> WaiterReport {
    let stop_note = stop_child(child, group);
    let outcome = child.wait();
    WaiterReport {
        outcome,
        completed_at: Instant::now(),
        stop_note: Some(stop_note),
    }
}

/// Publishes the completion instant before the channel send.
fn publish_completion(slot: &Mutex<Option<Instant>>, at: Instant) {
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(at);
    }
}

/// Stops an unreaped child and its group, returning a diagnostic note.
///
/// The group signal reaches every descendant that stayed in the group. The
/// direct child is killed even without a group, so an interactive session that
/// kept the foreground group still ends at its deadline.
fn stop_child(child: &mut Child, group: Option<SignallableGroup>) -> String {
    stop_child_with(child, group, send_group_kill)
}

/// [`stop_child`] with the group signaller supplied by the caller.
///
/// Tests drive this with a real child and a recording signaller, so the stop
/// sequence is checked without ever running `/bin/kill`.
fn stop_child_with(
    child: &mut Child,
    group: Option<SignallableGroup>,
    signal: impl FnOnce(SignallableGroup) -> io::Result<()>,
) -> String {
    let note = group.map_or_else(String::new, |admitted| match signal(admitted) {
        Ok(()) => String::new(),
        Err(err) => format!(" (could not stop the process group: {err})"),
    });
    child.kill().ok();
    note
}

/// Waits one poll interval for the waiter, classifying what it reported.
fn next_waiter_event(
    receiver: &Receiver<WaiterReport>,
    target: &WaitTarget<'_>,
) -> Option<WaiterEvent> {
    let wait = target
        .deadline
        .saturating_duration_since(Instant::now())
        .min(DEADLINE_POLL_INTERVAL);
    match receiver.recv_timeout(wait) {
        Ok(report) => Some(classify(report, target)),
        Err(RecvTimeoutError::Timeout) => None,
        Err(RecvTimeoutError::Disconnected) => Some(WaiterEvent::Lost(spawn_error(
            target.program,
            &io::Error::other("the command waiter ended without a status"),
        ))),
    }
}

/// Classifies one report against the deadline.
fn classify(report: WaiterReport, target: &WaitTarget<'_>) -> WaiterEvent {
    match (report.outcome, report.completed_at) {
        (Ok(status), at) if at < target.deadline => WaiterEvent::Finished(status),
        (Ok(_), _) => WaiterEvent::FinishedLate,
        (Err(err), _) => WaiterEvent::Lost(spawn_error(target.program, &err)),
    }
}

/// Drains a timed completion, or requests a stop and reports the expiry.
///
/// The caller may be descheduled while the waiter records a completion that
/// happened before the deadline. When the shared state says the child
/// completed in time, the result is awaited even if the channel delivery
/// itself is late. A completion recorded after the deadline proves the child
/// has already been reaped, so it is reported without signalling anything.
fn drain_or_expire(
    receiver: &Receiver<WaiterReport>,
    completion: &CompletionSlot,
    target: &WaitTarget<'_>,
) -> Result<ExitStatus, SyncError> {
    match recorded_completion(completion) {
        Some(at) if at < target.deadline => await_recorded(receiver, target),
        Some(_) => Err(deadline_error(target.program, String::new())),
        None => request_stop_and_expire(receiver, target),
    }
}

/// Reads the completion instant the waiter published, if any.
fn recorded_completion(completion: &CompletionSlot) -> Option<Instant> {
    completion.lock().ok().and_then(|slot| *slot)
}

/// Awaits the report for a completion the slot recorded before the deadline.
fn await_recorded(
    receiver: &Receiver<WaiterReport>,
    target: &WaitTarget<'_>,
) -> Result<ExitStatus, SyncError> {
    receiver.recv().map_or_else(
        |_| Err(deadline_error(target.program, String::new())),
        |report| report_outcome(report, target),
    )
}

/// Asks the waiter to stop the child and reports the expiry.
///
/// The wait for confirmation is bounded: a child stuck in uninterruptible I/O
/// cannot be reaped, and the caller must still return at its deadline. The
/// waiter keeps trying after the caller has gone, so a request the waiter has
/// not answered inside the grace is reported as unconfirmed rather than done.
/// A report that still records a completion before the deadline is accepted:
/// the waiter may have reaped the child just as the caller read the shared
/// state.
fn request_stop_and_expire(
    receiver: &Receiver<WaiterReport>,
    target: &WaitTarget<'_>,
) -> Result<ExitStatus, SyncError> {
    target.stop.request();
    match receiver.recv_timeout(STOP_CONFIRMATION_GRACE) {
        Ok(report) if report.completed_at < target.deadline => report_outcome(report, target),
        Ok(report) => Err(deadline_error(
            target.program,
            report.stop_note.unwrap_or_default(),
        )),
        Err(_) => Err(deadline_error(
            target.program,
            String::from(UNCONFIRMED_STOP_NOTE),
        )),
    }
}

/// Returns the status a report carries, or the error that replaced it.
fn report_outcome(report: WaiterReport, target: &WaitTarget<'_>) -> Result<ExitStatus, SyncError> {
    match report.outcome {
        Ok(status) => Ok(status),
        Err(err) => Err(spawn_error(target.program, &err)),
    }
}

/// Builds the error a call reports when it outlives its deadline.
fn deadline_error(program: &str, stop_note: String) -> SyncError {
    SyncError::DeadlineExceeded {
        program: program.to_owned(),
        stop_note,
    }
}

/// Builds the error a failed spawn or wait reports.
fn spawn_error(program: &str, err: &io::Error) -> SyncError {
    SyncError::Spawn {
        program: program.to_owned(),
        message: err.to_string(),
    }
}

#[cfg(test)]
#[path = "waiter_tests.rs"]
mod tests;
