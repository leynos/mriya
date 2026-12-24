//! Deterministic tests for external reaping before pinning and PID reuse.
//!
//! The spawn-time pidfd anchors the original leader from creation. These tests
//! externally reap that leader, spawn a live replacement in its own process
//! group, and register the reaped original with the replacement's group ID to
//! simulate that numeric ID being reused. The spawn-time pidfd still pins the
//! original, so terminating the registration stops the original descendant and
//! leaves the replacement and its group untouched.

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

/// External reaping before pinning and a reused numeric group ID do not
/// signal the replacement child or its process group.
#[cfg(target_os = "linux")]
#[test]
fn external_reap_before_pin_keeps_the_original_anchor_and_spares_replacement() {
    let original = spawn_and_externally_reap_original();
    let replacement = spawn_replacement();

    let Some(pin) = mriya_process_group::PinnedLeader::pin(&original.child) else {
        panic!("the spawn-time pidfd still pins the externally reaped original");
    };
    accept_matching_pin(&replacement.child);
    terminate_reused_registration(original, pin, replacement.child.id());
    assert_replacement_untouched(&replacement);

    cleanup_replacement(replacement);
}

/// A child spawned without `create_pidfd(true)` cannot be pinned, so callers
/// refuse to signal it.
#[cfg(target_os = "linux")]
#[test]
fn a_child_without_a_spawn_time_pidfd_cannot_be_pinned() {
    let Ok(mut child) = Command::new("true").process_group(0).spawn() else {
        panic!("the unpinned probe child should start");
    };

    assert!(
        mriya_process_group::PinnedLeader::pin(&child).is_none(),
        "a child without a spawn-time pidfd must not be pinned"
    );
    if let Err(error) = child.wait() {
        panic!("the unpinned probe child should be reaped: {error}");
    }
}

/// The replacement's own spawn-time pidfd still pins its live identity.
#[cfg(target_os = "linux")]
fn accept_matching_pin(replacement: &Child) {
    assert!(
        mriya_process_group::PinnedLeader::pin(replacement).is_some(),
        "the replacement's own spawn-time pidfd still pins it"
    );
}

/// Registers the reaped original under the replacement's reused numeric group
/// ID, then terminates it through its spawn-time pidfd.
#[cfg(target_os = "linux")]
fn terminate_reused_registration(
    original: Original,
    pin: mriya_process_group::PinnedLeader,
    reused_group: u32,
) {
    let id = NEXT_CHILD_ID.fetch_add(1, Ordering::Relaxed);
    lock_registry().children.push(RegisteredChild {
        id,
        scope: None,
        child: original.child,
        pgid: Some(reused_group),
        pin: Some(pin),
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
            entry.terminated,
            "the pinned registration must be terminated"
        );
        assert_eq!(
            entry.release,
            LeaderRelease::Reaped,
            "the externally reaped leader is recorded as reaped"
        );
        note
    };
    assert!(note.is_empty(), "{note:?}");
    wait_for_process_gone(original.descendant);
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

/// An original child with a spawn-time pidfd, its group descendant, and the
/// original already externally reaped.
#[cfg(target_os = "linux")]
struct Original {
    /// The original leader handle, still holding its spawn-time pidfd.
    child: Child,
    /// Background descendant left in the original leader's process group.
    descendant: u32,
}

/// Spawns an original leader whose background `sleep` shares its group, waits
/// for the leader to exit, and has an external reaper collect it.
#[cfg(target_os = "linux")]
fn spawn_and_externally_reap_original() -> Original {
    let Ok(sandbox) = TempDir::new() else {
        panic!("the original sandbox should be created");
    };
    let Ok(dir) = Dir::open_ambient_dir(sandbox.path(), ambient_authority()) else {
        panic!("the original sandbox should open");
    };
    let pid_file = sandbox.path().join("original-descendant.pid");
    let script = format!(
        "sleep 30 & echo $! > {pid}; exit 0",
        pid = escape(pid_file.to_string_lossy())
    );
    let Ok(child) = Command::new("sh")
        .arg("-c")
        .arg(script)
        .process_group(0)
        .create_pidfd(true)
        .spawn()
    else {
        panic!("the original shell should start");
    };
    let descendant = wait_for_recorded_pid(&dir, "original-descendant.pid");
    let pid = Pid::from_child(&child);
    wait_for_zombie(pid);
    let Ok(reaped) = waitid(WaitId::Pid(pid), WaitIdOptions::EXITED) else {
        panic!("the external reaper must collect the original child");
    };
    assert!(reaped.is_some(), "the zombie original must be reaped");
    assert_process_alive(descendant, "the original descendant must stay alive");
    Original { child, descendant }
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
        panic!("the replacement sandbox should be created");
    };
    let Ok(dir) = Dir::open_ambient_dir(sandbox.path(), ambient_authority()) else {
        panic!("the replacement sandbox should open");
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

/// Waits until `pid` can no longer be observed in the process table.
#[cfg(target_os = "linux")]
fn wait_for_process_gone(pid: u32) {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match process_is_alive(pid) {
            Ok(false) => return,
            Ok(true) => {}
            Err(error) => panic!("the liveness probe must run: {error}"),
        }
        assert!(
            Instant::now() < deadline,
            "process {pid} survived the pinned group stop"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Stops the replacement's own process group through its test-only pin.
#[cfg(target_os = "linux")]
fn cleanup_replacement(mut replacement: Replacement) {
    let Some(pin) = mriya_process_group::PinnedLeader::pin(&replacement.child) else {
        panic!("the replacement can be pinned");
    };
    if let Err(error) = pin.kill_group(&replacement.child) {
        panic!("cleanup group kill should run: {error}");
    }
    if let Err(error) = pin.kill_leader() {
        panic!("cleanup leader kill should run: {error}");
    }
    if let Err(error) = replacement.child.wait() {
        panic!("the replacement leader should be reaped: {error}");
    }
    wait_for_process_gone(replacement.descendant);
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
