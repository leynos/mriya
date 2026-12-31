//! Non-leader spawn thread used by the freeze regression test.
//!
//! The helper starts this thread only when `MRIYA_TEST_SPAWN_THREAD` is set.
//! It repeatedly launches a sleeper process and appends its PID to
//! `spawn-thread.pid`, giving the parent a running record of a non-leader
//! thread that keeps attempting to start a process. A freeze that stopped
//! only the thread-group leader would let the log keep growing while the
//! parent discovers fixture groups; the parent's test asserts the log stops
//! growing once the freeze completes.

#![cfg(target_os = "linux")]

use std::{
    io::Write as _,
    process::{Command, Stdio},
    time::Duration,
};

use camino::Utf8Path;
use cap_std::{
    ambient_authority,
    fs_utf8::{Dir, OpenOptions},
};

use super::controlled_signals_support::SPAWN_LOG_FILE;

/// Starts the spawn thread for `root` and detaches it for the helper's life.
///
/// The helper process is killed by the parent, so the thread never exits on
/// its own and its handle is not joined.
pub(super) fn start(root: &Utf8Path) {
    let owned = root.to_owned();
    let _detached = std::thread::Builder::new()
        .name(String::from("fixture-spawner"))
        .spawn(move || spawn_loop(&owned));
}

/// Launch loop: opens the sandbox root once, then spawns until it fails.
fn spawn_loop(root: &Utf8Path) {
    let Ok(dir) = Dir::open_ambient_dir(root, ambient_authority()) else {
        return;
    };
    loop {
        if !spawn_one(&dir, root) {
            return;
        }
    }
}

/// Spawns one sleeper, records its PID, holds it briefly, then reaps it.
///
/// The brief hold keeps each sleeper in `/proc` long enough for the parent's
/// child-set comparison to observe a thread that would otherwise keep spawning
/// during discovery.
///
/// # Returns
///
/// `true` when another iteration should run, or `false` when spawning failed.
fn spawn_one(dir: &Dir, root: &Utf8Path) -> bool {
    let Ok(mut sleeper) = Command::new("sleep")
        .arg("60")
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let pid = sleeper.id();
    if let Ok(mut file) =
        dir.open_with(SPAWN_LOG_FILE, OpenOptions::new().create(true).append(true))
    {
        let _written = file.write_all(format!("{pid}\n").as_bytes());
    }
    std::thread::sleep(Duration::from_millis(50));
    let _killed = sleeper.kill();
    let _reaped = sleeper.wait();
    true
}
