//! Cancellation bounds for an otherwise unbounded streaming run.

use std::{
    ffi::OsString,
    time::{Duration, Instant},
};

use shell_escape::unix::escape;
use tempfile::TempDir;

use crate::{
    cancel::{CancelHandle, Signal},
    sync::{CommandRunner, StreamingCommandRunner, SyncError},
};

/// A cancelled unbounded run returns even when a descendant holds the pipe.
///
/// `setsid` starts the descendant in its own session, so the group kill that
/// stops the direct child cannot reach it: it keeps the inherited output pipe
/// open, and the drain must detach with the survivor note rather than wait.
/// The descendant writes a marker before it sleeps, and the canceller waits
/// for that marker, so cancellation cannot fire before the pipe is held and
/// silently skip the drain path this test exists to exercise.
#[test]
fn a_cancelled_streaming_run_detaches_a_descendant_holding_the_pipe() {
    let sandbox = TempDir::new().expect("the sandbox should be created");
    let started_marker = sandbox.path().join("descendant.started");
    // The path is passed as `$0` rather than interpolated into the script, so
    // shell quoting in the path cannot break the nested command.
    let script = format!(
        "setsid sh -c 'printf started > \"$0\"; sleep 30' {marker} & exit 0",
        marker = escape(started_marker.to_string_lossy())
    );

    let (cancel, cancellation) = CancelHandle::channel(crate::sync::kill_active_children);
    let runner = StreamingCommandRunner::new(cancellation.scope());
    let started = Instant::now();
    let canceller = std::thread::spawn(move || {
        let limit = Instant::now() + Duration::from_secs(5);
        let marker_seen = loop {
            if started_marker.exists() {
                break true;
            }
            if Instant::now() >= limit {
                break false;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        // Cancel even when the marker never appears, so a broken script fails
        // the assertion instead of hanging the suite.
        cancel.cancel(Signal::Interrupt);
        marker_seen
    });

    let result = runner.run("sh", &[OsString::from("-c"), OsString::from(script)]);
    let elapsed = started.elapsed();
    let marker_seen = canceller
        .join()
        .expect("the canceller thread should finish");

    assert!(
        marker_seen,
        "the descendant must start and hold the pipe before cancellation"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "cancellation must bound the drain, took {elapsed:?}"
    );
    match result {
        Err(SyncError::Cancelled { stop_note, .. }) => assert!(
            stop_note.contains("descendant may remain alive"),
            "the detached descendant must be reported: {stop_note:?}"
        ),
        other => panic!("expected SyncError::Cancelled, got {other:?}"),
    }
}
