//! Deterministic interleavings between reaping and reporting.
//!
//! The stop tests in `waiter_tests.rs` cover the group signaller itself.
//! These tests drive the waiter's post-reap window: a stop request arriving
//! after the waiter has reaped the leader must not signal the group, because
//! the numeric group ID may already have been reused.

/// Spawns a quick child in its own process group and returns it with its group.
#[cfg(unix)]
fn quick_grouped_child() -> (std::process::Child, mriya_process_group::SignallableGroup) {
    use std::{
        os::unix::process::CommandExt as _,
        process::{Command, Stdio},
    };

    use mriya_process_group::SignallableGroup;

    // A quick child that has already exited by the time the waiter observes
    // it. On Unix the waiter observes that exit unreaped, so the test drives
    // the explicit reap path below.
    let child = Command::new("sh")
        .arg("-c")
        .arg("exit 0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .expect("the child should start");
    let group = SignallableGroup::new(child.id()).expect("a spawned child has an ordinary ID");
    (child, group)
}

#[cfg(unix)]
#[test]
fn a_stop_requested_after_reaping_does_not_signal_the_group() {
    use std::{
        sync::{Arc, Mutex},
        time::Duration,
    };

    use mriya_process_group::SignallableGroup;

    use super::{super::waiter::StopRequest, WaiterParts, spawn_waiter_with};

    let (child, group) = quick_grouped_child();
    let stop = Arc::new(StopRequest::default());
    let reap = Arc::new(StopRequest::default());
    let signalled = Arc::new(Mutex::new(Vec::new()));
    let signalled_for_waiter = Arc::clone(&signalled);

    let (reaped_tx, reaped_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let stop_for_hook = Arc::clone(&stop);
    let after_reap = move || {
        // Runs after `child.wait()` has reaped the leader and before the
        // waiter sends its report. Requesting a stop here models a caller
        // whose stop arrives in that window.
        stop_for_hook.request();
        reaped_tx
            .send(())
            .expect("the test receives the post-reap notice");
        release_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the test releases the hook");
    };
    let signal_for_waiter = move |admitted: SignallableGroup| {
        signalled_for_waiter
            .lock()
            .expect("the signal log should not be poisoned")
            .push(admitted.get());
        Ok(())
    };

    let (exit_receiver, report_receiver, completion) = spawn_waiter_with(WaiterParts {
        child,
        group: Some(group),
        stop: Arc::clone(&stop),
        reap: Arc::clone(&reap),
        signal: signal_for_waiter,
        after_reap,
    });

    await_exit_and_publication(&exit_receiver, &completion);
    reap.request();
    await_hook_and_release(&reaped_rx, &stop, &release_tx);
    let _report = report_receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("the waiter should report the reaped child");
    assert!(
        signalled
            .lock()
            .expect("the signal log should not be poisoned")
            .is_empty(),
        "no process group may be signalled after its leader was reaped"
    );
}

/// Waits for the exit notice and checks the completion slot was published.
#[cfg(unix)]
fn await_exit_and_publication(
    exit_receiver: &std::sync::mpsc::Receiver<super::super::waiter::ExitSignal>,
    completion: &super::super::waiter::CompletionSlot,
) {
    use super::super::waiter::ExitSignal;

    match exit_receiver
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the waiter should observe the exit")
    {
        ExitSignal::Exited(_) => {}
        other @ ExitSignal::Failed(_) => panic!("expected an exit notice, got {other:?}"),
    }
    assert!(
        completion
            .lock()
            .expect("the completion slot should not be poisoned")
            .is_some(),
        "the exit instant must be published before the reap"
    );
}

/// Waits for the post-reap hook, checks the stop request, and releases it.
#[cfg(unix)]
fn await_hook_and_release(
    reaped_rx: &std::sync::mpsc::Receiver<()>,
    stop: &super::super::waiter::StopRequest,
    release_tx: &std::sync::mpsc::Sender<()>,
) {
    reaped_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the waiter should reach the post-reap window");
    assert!(stop.is_requested(), "the hook must request the stop");
    release_tx
        .send(())
        .expect("the waiter should still be waiting on the hook");
}
