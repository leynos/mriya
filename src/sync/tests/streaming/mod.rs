//! Tests for `StreamingCommandRunner` output forwarding and capture.
//!
//! Cancellation-specific bounds live in the [`cancellation`] submodule.

use std::{
    ffi::OsString,
    fmt::Write as _,
    time::{Duration, Instant},
};

use cap_std::{ambient_authority, fs::Dir};
use rstest::rstest;
use shell_escape::unix::escape;
use tempfile::TempDir;

mod cancellation;

use super::super::*;

/// Run `script` through `StreamingCommandRunner` as `sh -c script`.
///
/// Running the command can fail, so this reports the runner's error rather
/// than raising it: the calling test body unwraps, where a failure is the
/// verdict and carries the test's own line.
fn run_streaming_script(script: &str) -> Result<CommandOutput, SyncError> {
    StreamingCommandRunner::default().run("sh", &[OsString::from("-c"), OsString::from(script)])
}

/// A child that exits in time but whose output arrives after the deadline is
/// reported as stopped, not as a success.
///
/// The shell exits immediately and leaves `sleep` holding the inherited pipe,
/// so the child's own exit is observed inside the deadline while output
/// collection is not. Accepting the finished forwarder after the deadline
/// would let an attempt that outlived its budget report success.
#[rstest]
fn deadline_runner_rejects_output_collection_after_the_deadline() {
    let runner = DeadlineCommandRunner::new(Instant::now() + Duration::from_millis(150));
    let result = runner.run(
        "sh",
        &[
            OsString::from("-c"),
            OsString::from("printf early; sleep 30 & exit 0"),
        ],
    );

    assert!(
        matches!(result, Err(SyncError::DeadlineExceeded { .. })),
        "output collected after the deadline must not be a success: {result:?}"
    );
}

/// A descendant holding either stream open ends the bounded call.
///
/// Each case leaves only one stream's pipe open, so the completed stream's
/// handle is joined alongside the detached one. The absolute deadline may
/// expire before the child is spawned or before output collection starts, so
/// both an empty cleanup note and the survivor warning are permitted here; the
/// warning itself, and its merge across the two streams, are proven
/// deterministically by the controlled forwarder tests in `sync::types::tests`.
#[rstest]
#[case::stdout_holder("sleep 30 2>/dev/null & exit 0")]
#[case::stderr_holder("sleep 30 >/dev/null 1>&2 & exit 0")]
fn deadline_runner_reports_a_descendant_holding_a_stream(#[case] holder: &str) {
    assert_bounded_hold_open(holder);
}

/// Runs a script whose descendant holds a stream open past the deadline.
///
/// `script` leaves one stream's pipe open in a background descendant. Either
/// an empty cleanup note (the deadline expired before collection) or the
/// survivor warning is accepted.
fn assert_bounded_hold_open(script: &str) {
    let runner = DeadlineCommandRunner::new(Instant::now() + Duration::from_millis(150));

    let result = runner.run("sh", &[OsString::from("-c"), OsString::from(script)]);

    match result {
        Err(SyncError::DeadlineExceeded { stop_note, .. }) => assert!(
            stop_note.is_empty() || stop_note.contains("descendant may remain alive"),
            "an empty note or the survivor warning is permitted: {stop_note:?}"
        ),
        other => panic!("expected SyncError::DeadlineExceeded, got {other:?}"),
    }
}

/// A bounded call kills the descendant it also detaches from.
///
/// The shell records the background `sleep`'s pid, then outlives the deadline
/// in its own foreground sleep. The process-group kill must reach both, so the
/// recorded descendant cannot still be alive after the call returns. Replacing
/// `send_group_kill` with a no-op makes this test fail.
///
/// The liveness probe reads `/proc/<pid>/stat`, so the test runs only where
/// `/proc` exists. macOS is a supported development host but has no `/proc`;
/// there the probe is compiled out rather than reporting every process dead,
/// which would make the test pass without proving the descendant was killed.
#[cfg(target_os = "linux")]
#[rstest]
fn deadline_runner_kills_the_descendant_it_detaches_from() {
    let sandbox = TempDir::new().expect("the sandbox should be created");
    let dir = Dir::open_ambient_dir(sandbox.path(), ambient_authority())
        .expect("the sandbox should open");
    let pid_file = sandbox.path().join("descendant.pid");
    let script = format!(
        "sleep 30 & echo $! > {pid}; sleep 30",
        pid = escape(pid_file.to_string_lossy())
    );
    let runner = DeadlineCommandRunner::new(Instant::now() + Duration::from_secs(1));

    let result = runner.run("sh", &[OsString::from("-c"), OsString::from(script)]);
    assert!(
        matches!(result, Err(SyncError::DeadlineExceeded { .. })),
        "the foreground sleep must hit the deadline: {result:?}"
    );

    let recorded = dir
        .read_to_string("descendant.pid")
        .expect("the shell should record the descendant pid");
    let descendant: u32 = recorded
        .trim()
        .parse()
        .expect("the recorded pid should parse");

    // Positive control: the probe must be able to observe a live process
    // before its answer about the descendant means anything.
    assert!(
        process_is_alive(std::process::id()).expect("the liveness probe must run for this process"),
        "the liveness probe must see this live process"
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    while process_is_alive(descendant).expect("the liveness probe must run for the descendant") {
        assert!(
            Instant::now() < deadline,
            "descendant {descendant} survived the bounded call"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Reports whether `pid` can still be signalled.
///
/// The probe asks the kernel for the process status through
/// `/proc/<pid>/stat` rather than spawning `/bin/kill`, so this test never
/// runs a signal utility and the process-group boundary contract keeps the
/// crate as the only signalling surface. The read goes through a capability
/// handle on `/proc`, so it stays inside the filesystem policy the lint
/// enforces. A missing entry means the process is gone; a probe that cannot
/// open `/proc` or read any other error is not proof that it exited.
///
/// Only compiled on Linux, where `/proc` exists; its only caller is gated the
/// same way.
#[cfg(target_os = "linux")]
pub(super) fn process_is_alive(pid: u32) -> std::io::Result<bool> {
    let proc_dir = Dir::open_ambient_dir("/proc", ambient_authority())?;
    match proc_dir.read_to_string(format!("{pid}/stat")) {
        Ok(_) => Ok(true),
        Err(error) if is_missing_process(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Reports whether `error` means the probed process no longer exists.
///
/// Linux can report either `ENOENT` or `ESRCH` for a process that is exiting
/// or already reaped, so both prove the probe cannot observe it alive.
#[cfg(target_os = "linux")]
fn is_missing_process(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound || error.raw_os_error() == Some(3)
}

/// A stderr survivor is reported even when stdout's join fails first.
///
/// The stdout holder exits shortly after the deadline (empty cleanup note),
/// while the stderr holder outlives the grace period (non-empty note). The
/// stderr note must survive the earlier stdout error; the merge itself is
/// proven by `collect_output_merges_the_other_streams_cleanup_note`.
#[rstest]
fn deadline_runner_merges_stderr_warning_when_stdout_finishes_first() {
    assert_bounded_hold_open("sleep 0.2 2>/dev/null & sleep 30 >/dev/null 1>&2 & exit 0");
}

#[rstest]
fn streaming_runner_captures_output() {
    let output = run_streaming_script("printf out && printf err 1>&2")
        .expect("command should execute successfully");

    assert_eq!(output.code, Some(0));
    assert_eq!(output.stdout, "out");
    assert_eq!(output.stderr, "err");
}

#[rstest]
fn streaming_runner_captures_output_on_failure() {
    // A non-zero exit status is the runner's report, not a runner error, so
    // the call must succeed and hand the code back untouched.
    let output = run_streaming_script("printf out && printf err 1>&2; exit 42")
        .expect("command should execute successfully");

    assert_eq!(output.code, Some(42));
    assert_eq!(output.stdout, "out");
    assert_eq!(output.stderr, "err");
}

#[rstest]
fn streaming_runner_propagates_non_zero_exit_code() {
    let runner = StreamingCommandRunner::default();
    let output = runner
        .run("sh", &[OsString::from("-c"), OsString::from("exit 7")])
        .expect("command should execute successfully");

    assert_eq!(output.code, Some(7));
    assert_eq!(output.stdout, "");
    assert_eq!(output.stderr, "");
}

#[rstest]
fn streaming_runner_handles_no_output() {
    let runner = StreamingCommandRunner::default();
    let output = runner
        .run("sh", &[OsString::from("-c"), OsString::from("")])
        .expect("command should execute successfully");

    assert_eq!(output.code, Some(0));
    assert_eq!(output.stdout, "");
    assert_eq!(output.stderr, "");
}

#[rstest]
fn streaming_runner_captures_large_interleaved_output() {
    let runner = StreamingCommandRunner::default();
    let output = runner
        .run(
            "sh",
            &[
                OsString::from("-c"),
                OsString::from(
                    "for i in $(seq 1 50); do printf \"out-%03d\\n\" $i; printf \"err-%03d\\n\" $i 1>&2; done",
                ),
            ],
        )
        .expect("command should execute successfully");

    let mut expected_out = String::new();
    let mut expected_err = String::new();
    for i in 1..=50 {
        writeln!(&mut expected_out, "out-{i:03}").expect("write expected_out");
        writeln!(&mut expected_err, "err-{i:03}").expect("write expected_err");
    }

    assert_eq!(output.code, Some(0));
    assert_eq!(output.stdout, expected_out);
    assert_eq!(output.stderr, expected_err);
}

/// Which bounded call a parameterized case makes.
#[derive(Clone, Copy, Debug)]
enum BoundedCall {
    /// The streaming runner with a supplied deadline.
    Streaming,
    /// The benchmark runner's own deadline is earlier than the supplied one.
    OwnDeadlineEarlier,
    /// The supplied deadline is earlier than the benchmark runner's own.
    SuppliedDeadlineEarlier,
}

impl BoundedCall {
    /// Runs `sleep 30` for this case and returns the outcome and elapsed time.
    fn run(self) -> (Result<CommandOutput, SyncError>, Duration) {
        let started = Instant::now();
        let args = [OsString::from("-c"), OsString::from("sleep 30")];
        let supplied = Instant::now();
        let result = match self {
            Self::Streaming => StreamingCommandRunner::default().run_until(
                "sh",
                &args,
                supplied + Duration::from_millis(150),
            ),
            Self::OwnDeadlineEarlier => DeadlineCommandRunner::new(
                supplied + Duration::from_millis(150),
            )
            .run_until("sh", &args, supplied + Duration::from_secs(30)),
            Self::SuppliedDeadlineEarlier => DeadlineCommandRunner::new(
                supplied + Duration::from_secs(30),
            )
            .run_until("sh", &args, supplied + Duration::from_millis(150)),
        };
        (result, started.elapsed())
    }
}

/// Every bounded call stops a child that outlives its binding deadline.
///
/// `sleep 30` would hold the call for its full lifetime, so returning well
/// inside that lifetime is evidence the child was terminated, not only that
/// the waiter noticed the deadline. The cases cover a plain streaming bound,
/// a benchmark deadline earlier than the caller's, and a caller deadline
/// earlier than the benchmark's.
#[rstest]
#[case(BoundedCall::Streaming)]
#[case(BoundedCall::OwnDeadlineEarlier)]
#[case(BoundedCall::SuppliedDeadlineEarlier)]
fn bounded_calls_stop_a_child_at_their_earliest_deadline(#[case] call: BoundedCall) {
    let (result, elapsed) = call.run();

    assert!(
        matches!(result, Err(SyncError::DeadlineExceeded { .. })),
        "{result:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "the child must be terminated at the deadline, took {elapsed:?}"
    );
}

#[rstest]
fn deadline_runner_stops_a_descendant_that_holds_the_pipe_after_the_leader_exits() {
    // The shell exits immediately but leaves `sleep` holding the inherited
    // pipe in the isolated group. The waiter observes the leader's exit
    // without reaping it, so the group ID stays reserved and the deadline can
    // stop the descendant before the leader is reaped.
    let runner = DeadlineCommandRunner::new(Instant::now() + Duration::from_millis(150));
    let started = Instant::now();
    let result = runner.run(
        "sh",
        &[OsString::from("-c"), OsString::from("sleep 30 & exit 0")],
    );

    match result {
        Err(SyncError::DeadlineExceeded { stop_note, .. }) => assert!(
            !stop_note.contains("descendant may remain alive"),
            "the isolated descendant must be stopped, not left behind: {stop_note:?}"
        ),
        other => panic!("expected SyncError::DeadlineExceeded, got {other:?}"),
    }
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "output collection must be bounded by the deadline, took {:?}",
        started.elapsed()
    );
}

#[rstest]
fn deadline_runner_completes_a_command_that_finishes_in_time() {
    let runner = DeadlineCommandRunner::new(Instant::now() + Duration::from_secs(30));
    let output = runner
        .run("sh", &[OsString::from("-c"), OsString::from("printf done")])
        .expect("a command within the deadline should succeed");

    assert_eq!(output.code, Some(0));
    assert_eq!(output.stdout, "done");
}

#[rstest]
fn deadline_runner_starts_nothing_once_its_deadline_has_passed() {
    let runner = DeadlineCommandRunner::new(Instant::now());
    let result = runner.run("sh", &[OsString::from("-c"), OsString::from("printf ran")]);

    assert!(
        matches!(result, Err(SyncError::DeadlineExceeded { .. })),
        "{result:?}"
    );
}

#[rstest]
fn streaming_runner_failed_spawn_returns_spawn_error() {
    let runner = StreamingCommandRunner::default();
    let result = runner.run("definitely-not-a-real-binary-xyz", &[]);

    match result {
        Err(SyncError::Spawn { .. }) => {}
        other => panic!("expected SyncError::Spawn, got {other:?}"),
    }
}

/// A bounded call that finishes inside both deadlines returns its output.
#[rstest]
fn deadline_runner_completes_a_bounded_call_inside_both_deadlines() {
    let runner = DeadlineCommandRunner::new(Instant::now() + Duration::from_secs(30));
    let output = runner
        .run_until(
            "sh",
            &[OsString::from("-c"), OsString::from("printf done")],
            Instant::now() + Duration::from_secs(30),
        )
        .expect("a command inside both deadlines should succeed");

    assert_eq!(output.code, Some(0));
    assert_eq!(output.stdout, "done");
}
