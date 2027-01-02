//! Descendant cleanup tests for bounded command execution.
//!
//! These cases prove that a descendant which outlives a leader exiting early
//! is still stopped through the isolated process group, and that a positive
//! liveness control distinguishes a dead descendant from an unavailable probe.

use std::{
    ffi::OsString,
    time::{Duration, Instant},
};

use cap_std::{ambient_authority, fs::Dir};
use rstest::rstest;
use shell_escape::unix::escape;
use tempfile::TempDir;

use super::{super::*, streaming::process_is_alive};

/// A descendant is terminated even when the leader exits before the deadline.
///
/// The shell records the background `sleep`'s pid and exits immediately,
/// leaving the descendant holding both output pipes. The waiter keeps the
/// exited leader unreaped, so when the pipes stay open past the deadline it
/// can still safely kill the isolated group. Replacing the group signal with a
/// no-op, or reaping the leader as soon as it exits, leaves the descendant
/// alive and fails this test.
#[rstest]
fn deadline_runner_kills_a_descendant_after_the_leader_exits() {
    let sandbox = TempDir::new().expect("the sandbox should be created");
    let dir = Dir::open_ambient_dir(sandbox.path(), ambient_authority())
        .expect("the sandbox should open");
    let pid_file = sandbox.path().join("descendant.pid");
    let script = format!(
        "sleep 30 & echo $! > {pid}; exit 0",
        pid = escape(pid_file.to_string_lossy())
    );
    let runner = DeadlineCommandRunner::new(Instant::now() + Duration::from_millis(300));

    let result = runner.run("sh", &[OsString::from("-c"), OsString::from(script)]);
    assert!(
        matches!(result, Err(SyncError::DeadlineExceeded { .. })),
        "the held output pipes must hit the deadline: {result:?}"
    );

    let recorded = dir
        .read_to_string("descendant.pid")
        .expect("the shell should record the descendant pid");
    let descendant: u32 = recorded
        .trim()
        .parse()
        .expect("the recorded pid should parse");
    assert!(
        process_is_alive(std::process::id()).expect("the liveness probe must run for this process"),
        "the liveness probe must see this live process"
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    while process_is_alive(descendant).expect("the liveness probe must run for the descendant") {
        assert!(
            Instant::now() < deadline,
            "descendant {descendant} survived after the leader exited early"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
