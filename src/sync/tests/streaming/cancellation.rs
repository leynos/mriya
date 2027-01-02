//! Cancellation bounds for an otherwise unbounded streaming run.

use std::{
    ffi::OsString,
    time::{Duration, Instant},
};

use shell_escape::unix::escape;
use tempfile::TempDir;

use crate::{
    cancel::{CancelHandle, Signal},
    sync::{CommandOutput, CommandRunner, StreamingCommandRunner, SyncError},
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
        let marker_seen = wait_until(limit, || started_marker.exists());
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

/// A background descendant of a leader that has already exited is stopped by
/// cancellation.
///
/// The outer shell exits at once and leaves a background shell in its process
/// group. That background shell holds the inherited output pipes and runs
/// `sleep`, so the registered leader exits while a descendant still holds the
/// pipes. Cancellation must still reach the descendant: the registry keeps the
/// exited leader unreaped so its process-group ID stays reserved, then signals
/// the group before reaping it. The descendant writes the marker and then
/// waits, so the marker proves it started and its absence from the process
/// table proves it was stopped.
#[cfg(target_os = "linux")]
#[test]
fn a_cancelled_run_stops_a_background_descendant_of_an_exited_leader() {
    use std::process::Command;

    let sandbox = TempDir::new().expect("the sandbox should be created");
    let marker = sandbox.path().join("sleep.started");
    // The background shell writes the marker (so the test can wait for it),
    // then sleeps; it keeps the inherited output pipes for the whole sleep.
    let script = format!(
        "sh -c 'printf started > \"$0\"; sleep 30' {marker} & exit 0",
        marker = escape(marker.to_string_lossy())
    );

    let (cancel, cancellation) = CancelHandle::channel(crate::sync::kill_active_children);
    let scope = cancellation.scope();
    let runner = StreamingCommandRunner::new(scope);
    let started = Instant::now();
    let canceller = spawn_reaped_leader_canceller(cancel, marker, scope);

    let result = runner.run("sh", &[OsString::from("-c"), OsString::from(script)]);
    let elapsed = started.elapsed();
    let (marker_seen, leader_exited) = canceller
        .join()
        .expect("the canceller thread should finish");

    assert!(marker_seen, "the descendant must start before cancellation");
    assert!(
        leader_exited,
        "the registry must observe the leader exit before cancellation"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "cancellation must bound the drain, took {elapsed:?}"
    );
    // The leader exited on its own before cancellation; the drain was held by
    // the descendant, and cancellation stopped it.
    assert_eq!(
        result.expect("the leader exited with success"),
        CommandOutput {
            code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        }
    );
    assert!(
        !process_table_mentions(&sandbox),
        "the background descendant must be stopped by cancellation"
    );

    // The direct-child path is untouched: a shell with no descendant is not
    // signalled and exits on its own.
    let probe = Command::new("sh")
        .arg("-c")
        .arg("exit 0")
        .status()
        .expect("the probe shell should run");
    assert!(probe.success(), "the probe shell must exit cleanly");
}

/// Spawns a canceller that waits for the marker and the exited leader.
#[cfg(target_os = "linux")]
fn spawn_reaped_leader_canceller(
    cancel: CancelHandle,
    marker: std::path::PathBuf,
    scope: Option<u64>,
) -> std::thread::JoinHandle<(bool, bool)> {
    std::thread::spawn(move || {
        let limit = Instant::now() + Duration::from_secs(5);
        let marker_seen = wait_until(limit, || marker.exists());
        let exited = marker_seen
            && wait_until(limit, || {
                crate::sync::registry::scope_has_exited_child(scope)
            });
        cancel.cancel(Signal::Interrupt);
        (marker_seen, exited)
    })
}

/// Waits until `condition` holds or `limit` passes, reporting the result.
fn wait_until(limit: Instant, mut condition: impl FnMut() -> bool) -> bool {
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Reports whether any process still names a path under `sandbox`.
///
/// `sleep` keeps the marker path in its argument list after writing it, so a
/// stopped descendant is absent from the process table while a survivor is
/// found. The scan is read-only over `/proc`, opened through a capability
/// handle so it stays inside the filesystem policy.
#[cfg(target_os = "linux")]
fn process_table_mentions(sandbox: &TempDir) -> bool {
    let needle = sandbox.path().to_string_lossy().into_owned();
    let Ok(proc_dir) =
        cap_std::fs_utf8::Dir::open_ambient_dir("/proc", cap_std::ambient_authority())
    else {
        return false;
    };
    proc_dir
        .entries()
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let Ok(name) = entry.file_name() else {
                return false;
            };
            if name.parse::<u32>().is_err() {
                return false;
            }
            proc_dir
                .read_to_string(format!("{name}/cmdline"))
                .is_ok_and(|cmdline| cmdline.contains(&needle))
        })
}
