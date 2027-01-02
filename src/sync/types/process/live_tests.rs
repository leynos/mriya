//! Live process tests proving a tracked command stays immune to the first stop.

use std::{
    ffi::OsString,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use super::{StreamingRequest, run_streaming_tracked};
use crate::{
    run_control::{RunControl, StopReason},
    run_signal::{SignalEvent, SupervisorAction, handle_signal},
};

/// A tracked command is not cancelled by the control's first stop, but a
/// second stop terminates the active group through the registry pin.
#[test]
fn tracked_command_survives_one_stop_and_dies_on_the_next() {
    let control = RunControl::new();
    let worker_control = control.clone();
    let (sender, receiver) = mpsc::channel();
    let deadline = Instant::now() + Duration::from_secs(10);
    let worker = thread::spawn(move || {
        let result = run_streaming_tracked(
            StreamingRequest {
                program: "sleep",
                args: &["30".into()],
                deadline: Some(deadline),
                scope: None,
            },
            Some(&worker_control),
        );
        let _sent = sender.send(result.map(|output| output.code));
    });

    let first = handle_signal(&control, SignalEvent::Interrupt);
    assert!(
        matches!(first, SupervisorAction::Record(StopReason::Interrupted)),
        "the first signal must record the stop: {first:?}"
    );
    assert!(
        receiver.recv_timeout(Duration::from_millis(200)).is_err(),
        "the tracked command must keep running after the first signal"
    );
    wait_until_registered(&control);
    let second = handle_signal(&control, SignalEvent::Terminate);
    assert!(
        matches!(second, SupervisorAction::ForceExit { status: 130, .. }),
        "the second signal must force exit with the first signal status: {second:?}"
    );
    let outcome = receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("the second stop must terminate the tracked command");
    let exit_code = outcome.expect("the stopped child must still produce an output");
    assert!(
        exit_code != Some(0),
        "the stopped child must not report success: {exit_code:?}"
    );
    worker.join().expect("the worker thread finishes");
}

/// Spins until the worker registers its pinned child on `control`.
fn wait_until_registered(control: &RunControl) {
    let started = Instant::now();
    while !control.has_active_group() && started.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(1));
    }
}

/// Repeated stops terminate the active group through the spawn-time pin and
/// never fall back to signalling a numeric process-group id.
#[cfg(unix)]
#[test]
fn repeated_signal_stops_the_pinned_group_and_rights_are_not_reused() {
    let control = RunControl::new();
    let worker_control = control.clone();
    let (sender, receiver) = mpsc::channel();
    let deadline = Instant::now() + Duration::from_secs(10);
    let worker = thread::spawn(move || {
        let result = run_streaming_tracked(
            StreamingRequest {
                program: "sh",
                args: &[OsString::from("-c"), OsString::from("sleep 30 & wait")],
                deadline: Some(deadline),
                scope: None,
            },
            Some(&worker_control),
        );
        let _sent = sender.send(result);
    });

    // Registering the active group publishes the pinned child; wait for it so
    // the repeated signal targets this run rather than an empty registry.
    wait_until_registered(&control);
    let first =
        crate::run_signal::handle_signal(&control, crate::run_signal::SignalEvent::Interrupt);
    assert!(
        matches!(first, crate::run_signal::SupervisorAction::Record(_)),
        "first signal records: {first:?}"
    );
    let second =
        crate::run_signal::handle_signal(&control, crate::run_signal::SignalEvent::Terminate);
    assert!(
        matches!(
            second,
            crate::run_signal::SupervisorAction::ForceExit { .. }
        ),
        "second signal forces exit: {second:?}"
    );
    let outcome = receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("the pinned group must be terminated by the repeated signal");
    let output = outcome.expect("the killed pinned group still reports an output");
    assert!(output.code != Some(0), "killed group must not succeed");
    worker.join().expect("the worker thread finishes");

    // The registration is gone after completion, so a later forced-exit
    // attempt through the active group must refuse instead of signalling a
    // numeric id that could have been reused by another process group.
    assert!(
        !control.stop_active_group(),
        "an inactive group must not be signalled"
    );
}
