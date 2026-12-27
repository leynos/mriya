//! Shared process observation helpers for real-child sync tests.

use std::{
    path::Path,
    time::{Duration, Instant},
};

/// Waits for `path` to appear before the limit.
pub(super) fn wait_for_file(path: &Path, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if path.is_file() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    path.is_file()
}

/// Records whether the descendant PID is still present.
#[cfg(target_os = "linux")]
pub(super) fn pid_exists(pid: u32) -> bool { Path::new(&format!("/proc/{pid}")).exists() }

#[cfg(not(target_os = "linux"))]
pub(super) fn pid_exists(_pid: u32) -> bool { false }

/// Reads the recorded descendant PID.
///
/// The parent directory is opened as a capability handle, so the helper stays
/// inside the repository's filesystem policy rather than reading the ambient
/// path directly.
pub(super) fn read_pid(path: &Path) -> u32 {
    let parent = path
        .parent()
        .expect("the PID file must have a parent directory");
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the PID file name must be UTF-8");
    let dir = cap_std::fs::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .expect("the PID file directory should open");
    dir.read_to_string(name)
        .expect("the fixture should record the descendant PID")
        .trim()
        .parse::<u32>()
        .expect("the recorded PID must be numeric")
}

/// Waits for a stopped descendant to leave the process table.
///
/// The group signal is delivered asynchronously, so a descendant may still be
/// visible for a moment after the runner returns.
pub(super) fn wait_for_pid_gone(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while pid_exists(pid) {
        assert!(
            Instant::now() < deadline,
            "the descendant {pid} must be gone after the stop"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
