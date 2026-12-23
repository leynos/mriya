//! The child-owning waiter thread for a bounded command.
//!
//! The thread observes the child without reaping it on Unix, publishes the
//! exit instant, and only reaps after the caller asks it to: either because the
//! output pipes closed in time, or because the deadline stopped the isolated
//! group. Because only this thread observes and stops the child, a cached
//! numeric group ID is never signalled after the leader has been reaped.

use std::{
    io,
    process::{Child, ExitStatus},
    sync::{
        Arc,
        Mutex,
        mpsc::{self, Receiver},
    },
    thread,
    time::Instant,
};

use mriya_process_group::{SignallableGroup, send_group_kill};

use super::{
    streaming::DEADLINE_POLL_INTERVAL,
    waiter::{CompletionSlot, ExitSignal, StopRequest, WaiterReport},
};

/// How the waiter thread observed the leader's exit.
#[derive(Clone, Copy)]
enum Observation {
    /// The leader exited but is not reaped yet; its process-group ID is safe.
    #[cfg(unix)]
    ExitedUnreaped,
    /// The leader exited and was reaped by this observation.
    ExitedReaped(ExitStatus),
}

/// How waiting for the leader's first exit ended.
enum ExitOutcome {
    /// The leader exited and is still unreaped on Unix.
    #[cfg(unix)]
    Unreaped(Instant),
    /// The leader exited and this observation already reaped it.
    Reaped(Instant, ExitStatus, Option<String>),
    /// Waiting failed before any status.
    Failed(io::Error),
}

/// The inputs to [`spawn_waiter`].
struct WaiterParts<F, H> {
    /// Child process the thread owns.
    child: Child,
    /// Admitted process group for the child, when one exists.
    group: Option<SignallableGroup>,
    /// Request to stop the group and reap the child.
    stop: Arc<StopRequest>,
    /// Request to reap a child whose exit was observed unreaped on Unix.
    #[cfg(unix)]
    reap: Arc<StopRequest>,
    /// Group signaller.
    signal: F,
    /// Hook run immediately after the child is reaped.
    after_reap: H,
}

/// The waiter's shared references to stop state, signaller, and reap hook.
struct WaitContext<'a, F, H> {
    /// Request to stop the group and reap the child.
    stop: &'a StopRequest,
    /// Group signaller.
    signal: &'a F,
    /// Hook run immediately after the child is reaped.
    after_reap: &'a H,
}

/// Spawns the thread that owns `child` and reports its exit and reap.
///
/// `stop` asks the waiter to stop the isolated group and reap. `reap` asks it
/// to reap a leader whose exit was already observed and whose pipes have
/// closed. The completion instant is published before the exit notice is
/// sent, so the caller can accept a timely exit whose notice is delivered
/// late.
pub(super) fn spawn_waiter(
    child: Child,
    group: Option<SignallableGroup>,
    stop: Arc<StopRequest>,
    reap: Arc<StopRequest>,
) -> (Receiver<ExitSignal>, Receiver<WaiterReport>, CompletionSlot) {
    #[cfg(not(unix))]
    drop(reap);
    spawn_waiter_with(WaiterParts {
        child,
        group,
        stop,
        #[cfg(unix)]
        reap,
        signal: send_group_kill,
        after_reap: || {},
    })
}

/// [`spawn_waiter`] with its group signaller and post-reap observer supplied.
///
/// Production uses the real group signaller and a no-op observer. Tests pass
/// a recording signaller and an observer that requests a stop in the gap
/// between reaping and reporting, proving that no group is signalled after the
/// leader is reaped.
fn spawn_waiter_with<F, H>(
    parts: WaiterParts<F, H>,
) -> (Receiver<ExitSignal>, Receiver<WaiterReport>, CompletionSlot)
where
    F: Fn(SignallableGroup) -> io::Result<()> + Send + 'static,
    H: Fn() + Send + 'static,
{
    #[cfg(unix)]
    let WaiterParts {
        mut child,
        group,
        stop,
        reap,
        signal,
        after_reap,
    } = parts;
    #[cfg(not(unix))]
    let WaiterParts {
        mut child,
        group,
        stop,
        signal,
        after_reap,
    } = parts;
    let (exit_sender, exit_receiver) = mpsc::channel();
    let (report_sender, report_receiver) = mpsc::channel();
    let completion: CompletionSlot = Arc::new(Mutex::new(None));
    let published = Arc::clone(&completion);
    thread::spawn(move || {
        let context = WaitContext {
            stop: &stop,
            signal: &signal,
            after_reap: &after_reap,
        };
        match observe_exit(&mut child, group, &context) {
            ExitOutcome::Failed(err) => {
                drop(exit_sender.send(ExitSignal::Failed(err)));
            }
            ExitOutcome::Reaped(at, status, stop_note) => {
                publish_completion(&published, at);
                drop(exit_sender.send(ExitSignal::Exited(at)));
                drop(report_sender.send(WaiterReport::new(Ok(status), stop_note)));
            }
            #[cfg(unix)]
            ExitOutcome::Unreaped(at) => {
                publish_completion(&published, at);
                drop(exit_sender.send(ExitSignal::Exited(at)));
                let report = await_reap_or_stop(&mut child, group, &reap, &context);
                drop(report_sender.send(report));
            }
        }
    });
    (exit_receiver, report_receiver, completion)
}

/// Polls until the child exits or a stop is requested.
///
/// On the stop path the leader is still unreaped, so the group ID remains
/// reserved and the isolated group is stopped before the leader is reaped.
fn observe_exit<F, H>(
    child: &mut Child,
    group: Option<SignallableGroup>,
    context: &WaitContext<'_, F, H>,
) -> ExitOutcome
where
    F: Fn(SignallableGroup) -> io::Result<()>,
    H: Fn(),
{
    loop {
        if context.stop.is_requested() {
            return stop_and_reap(child, group, context);
        }
        match probe_exit(child) {
            Ok(None) => thread::sleep(DEADLINE_POLL_INTERVAL),
            Ok(Some(observation)) => return observed_exit(observation, context),
            Err(err) => return ExitOutcome::Failed(err),
        }
    }
}

/// Stops the group while the leader is unreaped, then reaps it.
fn stop_and_reap<F, H>(
    child: &mut Child,
    group: Option<SignallableGroup>,
    context: &WaitContext<'_, F, H>,
) -> ExitOutcome
where
    F: Fn(SignallableGroup) -> io::Result<()>,
    H: Fn(),
{
    let stop_note = stop_child_with(child, group, context.signal);
    match child.wait() {
        Ok(status) => ExitOutcome::Reaped(Instant::now(), status, Some(stop_note)),
        Err(err) => ExitOutcome::Failed(err),
    }
}

/// Turns one observed exit into the waiter's outcome.
fn observed_exit<F, H>(observation: Observation, context: &WaitContext<'_, F, H>) -> ExitOutcome
where
    F: Fn(SignallableGroup) -> io::Result<()>,
    H: Fn(),
{
    match observation {
        #[cfg(unix)]
        Observation::ExitedUnreaped => ExitOutcome::Unreaped(Instant::now()),
        Observation::ExitedReaped(status) => {
            (context.after_reap)();
            ExitOutcome::Reaped(Instant::now(), status, None)
        }
    }
}

/// Observes whether the leader has exited, without reaping it when possible.
///
/// `waitid` with `WNOWAIT` leaves the exited leader as a zombie, so its
/// process-group ID cannot be reused until the waiter reaps it. Only an exited
/// state is reported: a continued or stopped child is not a completion.
#[cfg(unix)]
fn probe_exit(child: &mut Child) -> io::Result<Option<Observation>> {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

    let raw_id = i32::try_from(child.id()).ok().filter(|id| *id > 0);
    let Some(pid) = raw_id.and_then(Pid::from_raw) else {
        return child
            .try_wait()
            .map(|status| status.map(Observation::ExitedReaped));
    };
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    let observed = rustix::io::retry_on_intr(|| waitid(WaitId::Pid(pid), options))
        .map_err(|err| io::Error::from_raw_os_error(err.raw_os_error()))?;
    let is_exit =
        observed.is_some_and(|status| status.exited() || status.killed() || status.dumped());
    Ok(is_exit.then_some(Observation::ExitedUnreaped))
}

/// Observes whether the leader has exited; other systems reap on observation.
#[cfg(not(unix))]
fn probe_exit(child: &mut Child) -> io::Result<Option<Observation>> {
    child
        .try_wait()
        .map(|status| status.map(Observation::ExitedReaped))
}

/// Waits for the caller to ask for a reap or a stop, then reaps the leader.
///
/// The stop path may signal the group because the leader is still unreaped and
/// keeps its process-group ID reserved until this thread reaps it.
#[cfg(unix)]
fn await_reap_or_stop<F, H>(
    child: &mut Child,
    group: Option<SignallableGroup>,
    reap: &StopRequest,
    context: &WaitContext<'_, F, H>,
) -> WaiterReport
where
    F: Fn(SignallableGroup) -> io::Result<()>,
    H: Fn(),
{
    loop {
        if context.stop.is_requested() {
            let stop_note = stop_child_with(child, group, context.signal);
            let outcome = child.wait();
            return WaiterReport::new(outcome, Some(stop_note));
        }
        if reap.is_requested() {
            let outcome = child.wait();
            (context.after_reap)();
            return WaiterReport::new(outcome, None);
        }
        thread::sleep(DEADLINE_POLL_INTERVAL);
    }
}

/// [`stop_child`] with the group signaller supplied by the caller.
///
/// Tests drive this with a real child and a recording signaller, so the stop
/// sequence is checked without ever running `/bin/kill`.
pub(super) fn stop_child_with(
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

/// Publishes the completion instant before the exit notice is sent.
fn publish_completion(slot: &Mutex<Option<Instant>>, at: Instant) {
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(at);
    }
}

#[cfg(test)]
#[path = "waiter_thread_tests.rs"]
mod tests;
