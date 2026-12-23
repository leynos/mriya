//! Linux pidfd pinning tests for registry termination.
//!
//! These tests use real Linux child processes and pidfds to prove that a
//! pinned leader can still be stopped after an external reaper collects it,
//! and that a wait failure with a pin stops the child while preserving the
//! original wait error.

use std::io;

use super::{identity::LeaderCheck, terminate::terminate_checked, *};

/// A pinned wait failure still stops the original group through the pidfd,
/// while the wait error reported to the caller is the original one.
#[cfg(target_os = "linux")]
#[test]
fn a_pinned_wait_failure_stops_the_child_and_preserves_the_error() {
    use std::{
        os::unix::process::CommandExt as _,
        process::Command,
        time::{Duration, Instant},
    };

    let child = Command::new("sleep")
        .arg("120")
        .process_group(0)
        .spawn()
        .expect("the sleep child should start");
    let pid = child.id();
    let (id, _) = register_child(None, child, true);
    assert!(
        lock_registry()
            .children
            .iter()
            .any(|entry| entry.id == id && entry.pin.is_some()),
        "the registered child must carry a pinned identity"
    );

    let failure = poll_registered_child_with(id, |_| {
        Err(io::Error::from_raw_os_error(
            rustix::io::Errno::CHILD.raw_os_error(),
        ))
    })
    .expect_err("an ECHILD wait failure must surface");
    assert_eq!(
        failure.error.raw_os_error(),
        Some(rustix::io::Errno::CHILD.raw_os_error()),
        "the original wait error is preserved"
    );
    assert!(failure.stop_note.is_empty(), "{:?}", failure.stop_note);

    let deadline = Instant::now() + Duration::from_secs(2);
    while process_is_alive(pid).expect("the liveness probe must run") {
        assert!(
            Instant::now() < deadline,
            "the pinned child {pid} survived its wait failure"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let handled = lock_registry()
        .children
        .iter()
        .find(|entry| entry.id == id)
        .is_some_and(|entry| entry.terminated && entry.release == LeaderRelease::Reaped);
    assert!(handled, "the pinned wait failure must stop the child");
    deregister_child(id);
}

/// Reaping the leader after its identity check succeeds but before signal
/// delivery must still stop the pinned original group.
///
/// The shell exits after starting a background `sleep`, so the leader is a
/// zombie when the check succeeds. The check then reaps it before the stop
/// runs. A numeric group lookup could now hit a reused group, but the pidfd
/// group signal still resolves the original process group and kills the
/// descendant.
#[cfg(target_os = "linux")]
#[test]
fn reaping_after_verification_still_stops_the_pinned_group() {
    let probe = spawn_pinned_probe();
    let (id, descendant) = install_pinned_probe(probe);
    let note = terminate_after_verification(id);
    assert!(note.is_empty(), "{note:?}");
    assert_descendant_stops(descendant);
    deregister_child(id);
}

/// The pinned leader, its group, and its still-running descendant.
#[cfg(target_os = "linux")]
struct PinnedProbe {
    /// Registered child, still unreaped as a zombie.
    child: std::process::Child,
    /// Process group led by the child.
    group: u32,
    /// Background descendant that stayed in the group.
    descendant: u32,
    /// Pidfd pinning the original leader.
    pin: mriya_process_group::PinnedLeader,
}

/// Spawns a zombie leader whose background `sleep` stays in its group.
#[cfg(target_os = "linux")]
fn spawn_pinned_probe() -> PinnedProbe {
    use std::{os::unix::process::CommandExt as _, process::Command};

    use cap_std::{ambient_authority, fs::Dir};
    use shell_escape::unix::escape;
    use tempfile::TempDir;

    let sandbox = match TempDir::new() {
        Ok(sandbox) => sandbox,
        Err(error) => panic!("the sandbox should be created: {error}"),
    };
    let dir = match Dir::open_ambient_dir(sandbox.path(), ambient_authority()) {
        Ok(dir) => dir,
        Err(error) => panic!("the sandbox should open: {error}"),
    };
    let pid_file = sandbox.path().join("descendant.pid");
    let script = format!(
        "sleep 30 & echo $! > {pid}; exit 0",
        pid = escape(pid_file.to_string_lossy())
    );
    let mut child = match Command::new("sh")
        .arg("-c")
        .arg(script)
        .process_group(0)
        .spawn()
    {
        Ok(child) => child,
        Err(error) => panic!("the probe shell should start: {error}"),
    };
    let group = child.id();
    let Some(pin) = mriya_process_group::PinnedLeader::pin(&child) else {
        panic!("a Linux child can be pinned");
    };
    let descendant = wait_for_recorded_pid(&dir, "descendant.pid");
    assert!(
        matches!(process_is_alive(std::process::id()), Ok(true)),
        "the liveness probe must see this live process"
    );
    assert!(
        matches!(process_is_alive(descendant), Ok(true)),
        "the descendant must be alive before the stop"
    );
    wait_for_zombie(&mut child);
    PinnedProbe {
        child,
        group,
        descendant,
        pin,
    }
}

/// Registers `probe` as held, returning its registration id and descendant.
#[cfg(target_os = "linux")]
fn install_pinned_probe(probe: PinnedProbe) -> (u64, u32) {
    let id = NEXT_CHILD_ID.fetch_add(1, Ordering::Relaxed);
    lock_registry().children.push(RegisteredChild {
        id,
        scope: None,
        child: probe.child,
        pgid: Some(probe.group),
        pin: Some(probe.pin),
        exited: false,
        release: LeaderRelease::Held,
        exit_status: None,
        terminated: false,
        stop_note: None,
        retained_after_runner: false,
    });
    (id, probe.descendant)
}

/// Stops `id` after checking the zombie leader and reaping it first.
#[cfg(target_os = "linux")]
fn terminate_after_verification(id: u64) -> String {
    let mut registry = lock_registry();
    let Some(entry) = registry.children.iter_mut().find(|entry| entry.id == id) else {
        panic!("the test registration is present");
    };
    let note = terminate_checked(
        entry,
        |probe_child| {
            let verified = super::identity::check_leader_identity(probe_child);
            assert_eq!(
                verified,
                LeaderCheck::Verified,
                "the zombie leader is still verifiable before the reap"
            );
            assert!(
                probe_child.wait().is_ok(),
                "the external reaper collects the leader"
            );
            LeaderCheck::Verified
        },
        crate::sync::types::process_kill_tree,
    );
    assert!(
        entry.terminated,
        "the registration must be marked terminated"
    );
    assert_eq!(
        entry.release,
        LeaderRelease::Reaped,
        "the pinned stop records the reaped state"
    );
    note
}

/// Waits for the descendant to leave the process table.
#[cfg(target_os = "linux")]
fn assert_descendant_stops(descendant: u32) {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match process_is_alive(descendant) {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => panic!("the liveness probe must run: {error}"),
        }
        assert!(
            Instant::now() < deadline,
            "descendant {descendant} survived the pinned group stop"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Waits for the shell to record its descendant's PID and returns it.
#[cfg(target_os = "linux")]
fn wait_for_recorded_pid(dir: &cap_std::fs::Dir, name: &str) -> u32 {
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

/// Waits until `child` is an unreaped zombie observed by `waitid`.
#[cfg(target_os = "linux")]
fn wait_for_zombie(child: &mut std::process::Child) {
    use std::time::{Duration, Instant};

    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

    let pid = Pid::from_child(child);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let observed = match waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        ) {
            Ok(observed) => observed,
            Err(error) => panic!("waitid on the probe leader must succeed: {error}"),
        };
        if observed.is_some() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the probe leader must exit within the budget"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Reports whether `pid` can still be observed in the process table.
#[cfg(target_os = "linux")]
fn process_is_alive(pid: u32) -> io::Result<bool> {
    use cap_std::{ambient_authority, fs::Dir};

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
