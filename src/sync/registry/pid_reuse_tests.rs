//! Deterministic tests for external reaping and PID reuse before pinning.
//!
//! The spawn-time pidfd anchors the original leader. These tests externally
//! reap that leader, spawn a live replacement in its own process group, and
//! then attempt to pin the reaped child. The replacement's PID stands in for
//! the numeric PID that pin acquisition would resolve after reuse. The test
//! proves the replacement's own spawn-time pidfd still pins it, while the
//! reaped original and a numeric lookup naming the replacement are both
//! refused without signalling the replacement or its process group.

use std::{
    io,
    os::{linux::process::CommandExt as _, unix::process::CommandExt as _},
    process::{Child, Command},
};

use cap_std::{ambient_authority, fs::Dir};
use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
use shell_escape::unix::escape;
use tempfile::TempDir;

use super::{terminate::terminate_with, *};

/// External reaping and simulated PID reuse before pin acquisition do not
/// signal the replacement child or its process group.
#[cfg(target_os = "linux")]
#[test]
fn external_reap_and_pid_reuse_before_pin_do_not_signal_replacement() {
    let original = spawn_and_externally_reap_original();
    let replacement = spawn_replacement();

    accept_matching_pin(&replacement.child);
    refuse_reused_pin(original, &replacement);
    assert_replacement_untouched(&replacement);

    cleanup_replacement(replacement);
}

/// The replacement's own spawn-time pidfd still pins its live identity.
#[cfg(target_os = "linux")]
fn accept_matching_pin(replacement: &Child) {
    use mriya_process_group::PinnedLeader;

    assert!(
        PinnedLeader::pin_for_pid(replacement, replacement.id()).is_some(),
        "the replacement's own spawn-time pidfd still pins it"
    );
}

/// The externally reaped original is refused for both a numeric lookup and a
/// lookup naming the replacement, and terminating the unpinned registration
/// reports a survivor warning without signalling.
#[cfg(target_os = "linux")]
fn refuse_reused_pin(original: Child, replacement: &Replacement) {
    use mriya_process_group::PinnedLeader;

    assert!(
        PinnedLeader::pin(&original).is_none(),
        "a reaped child cannot be pinned from its numeric PID"
    );
    assert!(
        PinnedLeader::pin_for_pid(&original, replacement.child.id()).is_none(),
        "a pidfd naming the replacement must not match the spawn-time pidfd"
    );

    let id = NEXT_CHILD_ID.fetch_add(1, Ordering::Relaxed);
    lock_registry().children.push(RegisteredChild {
        id,
        scope: None,
        child: original,
        pgid: Some(replacement.child.id()),
        pin: None,
        exited: false,
        release: LeaderRelease::Held,
        exit_status: None,
        terminated: false,
        stop_note: None,
        retained_after_runner: false,
    });
    let note = {
        let mut registry = lock_registry();
        let Some(entry) = registry.children.iter_mut().find(|entry| entry.id == id) else {
            panic!("the test registration is present");
        };
        let note = terminate_with(entry, crate::sync::types::process_kill_tree);
        assert!(
            entry.release.is_lost(),
            "an unpinned leader must be recorded as lost"
        );
        note
    };
    assert!(
        note.contains("identity could not be verified")
            && note.contains("a descendant may remain alive"),
        "{note:?}"
    );
    deregister_child(id);
}

/// Reports that the replacement leader and its descendant remain alive.
#[cfg(target_os = "linux")]
fn assert_replacement_untouched(replacement: &Replacement) {
    assert_process_alive(
        replacement.child.id(),
        "the replacement child must not be signalled",
    );
    assert_process_alive(
        replacement.descendant,
        "the replacement's process group must not be signalled",
    );
}

/// An original child with a spawn-time pidfd, already externally reaped.
#[cfg(target_os = "linux")]
fn spawn_and_externally_reap_original() -> Child {
    let Ok(original) = Command::new("true")
        .process_group(0)
        .create_pidfd(true)
        .spawn()
    else {
        panic!("the original child should start");
    };
    let pid = Pid::from_child(&original);
    wait_for_zombie(pid);
    let Ok(reaped) = waitid(WaitId::Pid(pid), WaitIdOptions::EXITED) else {
        panic!("the external reaper must collect the original child");
    };
    assert!(reaped.is_some(), "the zombie original must be reaped");
    original
}

/// A live replacement child leading its own process group with a descendant.
#[cfg(target_os = "linux")]
struct Replacement {
    /// Replacement leader process.
    child: Child,
    /// Background descendant in the replacement's process group.
    descendant: u32,
}

/// Spawns a replacement whose shell and background `sleep` share its group.
#[cfg(target_os = "linux")]
fn spawn_replacement() -> Replacement {
    let Ok(sandbox) = TempDir::new() else {
        panic!("the sandbox should be created");
    };
    let Ok(dir) = Dir::open_ambient_dir(sandbox.path(), ambient_authority()) else {
        panic!("the sandbox should open");
    };
    let pid_file = sandbox.path().join("replacement-descendant.pid");
    let script = format!(
        "sleep 30 & echo $! > {pid}; wait",
        pid = escape(pid_file.to_string_lossy())
    );
    let Ok(child) = Command::new("sh")
        .arg("-c")
        .arg(script)
        .process_group(0)
        .create_pidfd(true)
        .spawn()
    else {
        panic!("the replacement shell should start");
    };
    let descendant = wait_for_recorded_pid(&dir, "replacement-descendant.pid");
    assert_process_alive(child.id(), "the replacement leader must be alive");
    assert_process_alive(descendant, "the replacement descendant must be alive");
    Replacement { child, descendant }
}

/// Waits until `pid` is an unreaped zombie observed by `waitid`.
#[cfg(target_os = "linux")]
fn wait_for_zombie(pid: Pid) {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Ok(observed) = waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        ) else {
            panic!("waitid on the original child must succeed");
        };
        if observed.is_some() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the original child must exit within the budget"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Waits for the shell to record its descendant's PID and returns it.
#[cfg(target_os = "linux")]
fn wait_for_recorded_pid(dir: &Dir, name: &str) -> u32 {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(recorded) = dir.read_to_string(name) {
            let Ok(descendant) = recorded.trim().parse() else {
                panic!("the recorded pid should parse: {recorded:?}");
            };
            return descendant;
        }
        assert!(
            Instant::now() < deadline,
            "the shell must record the descendant pid"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Stops the replacement's own process group through its test-only pin.
#[cfg(target_os = "linux")]
fn cleanup_replacement(mut replacement: Replacement) {
    use std::time::{Duration, Instant};

    use mriya_process_group::PinnedLeader;

    let Some(pin) = PinnedLeader::pin(&replacement.child) else {
        panic!("the replacement can be pinned");
    };
    let Ok(()) = pin.kill_group() else {
        panic!("cleanup group kill should run");
    };
    let Ok(()) = pin.kill_leader() else {
        panic!("cleanup leader kill should run");
    };
    if let Err(error) = replacement.child.wait() {
        panic!("the replacement leader should be reaped: {error}");
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match process_is_alive(replacement.descendant) {
            Ok(false) => break,
            Ok(true) => {}
            Err(error) => panic!("the liveness probe must run: {error}"),
        }
        assert!(
            Instant::now() < deadline,
            "the replacement descendant must stop during cleanup"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Panics unless `pid` is still present in the process table.
#[cfg(target_os = "linux")]
fn assert_process_alive(pid: u32, message: &str) {
    match process_is_alive(pid) {
        Ok(true) => {}
        Ok(false) => panic!("{message}: process {pid} is gone"),
        Err(error) => panic!("the liveness probe must run: {error}"),
    }
}

/// Reports whether `pid` can still be observed in the process table.
#[cfg(target_os = "linux")]
fn process_is_alive(pid: u32) -> io::Result<bool> {
    let proc_dir = Dir::open_ambient_dir("/proc", ambient_authority())?;
    match proc_dir.read_to_string(format!("{pid}/stat")) {
        Ok(_) => Ok(true),
        Err(error) if is_missing_process(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Reports whether `error` means the probed process no longer exists.
#[cfg(target_os = "linux")]
fn is_missing_process(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(3)
}
