//! Tests for capture-only command execution.
//!
//! Collection SSHs and reverse transfers must capture their output without
//! forwarding it to the process streams, so the internal boundary-check marker
//! never reaches the workload's stdout. These cases prove the runner captures
//! the output, honours the deadline, and stops forwarding when capture-only is
//! requested, and that the collection entry points select the capture path.

#![cfg(unix)]

use std::{
    ffi::OsString,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use rstest::rstest;

use super::{
    super::{
        CollectionWorkspaceCommand,
        CommandOutput,
        CommandRunner,
        DeadlineCommandRunner,
        StreamingCommandRunner,
        SyncConfig,
        SyncError,
        Syncer,
    },
    fixtures::{base_config, networking},
};
use crate::{backend::InstanceNetworking, test_support::ScriptedRunner};

/// The variable that makes the test binary act as its own child.
const CHILD_VARIABLE: &str = "MRIYA_CAPTURE_ONLY_CHILD";

/// The libtest entry that runs in the child process.
const CHILD_TEST: &str = "sync::tests::capture::capture_only_child";

/// Text the child prints on stdout through a capture-only run.
const CAPTURED_STDOUT: &str = "captured-stdout-marker";

/// Text the child prints on stderr through a capture-only run.
const CAPTURED_STDERR: &str = "captured-stderr-marker";

/// One recorded command call and whether it used the capture-only path.
#[derive(Clone, Debug, Eq, PartialEq)]
struct RecordedCall {
    /// Program invoked.
    program: String,
    /// Whether a capture-only method was called.
    captured: bool,
    /// Whether a deadline reached the runner.
    had_deadline: bool,
}

/// A runner wrapper that records which capture-only methods were called.
#[derive(Clone)]
struct RecordingRunner {
    /// Underlying scripted responses.
    inner: ScriptedRunner,
    /// Recorded calls in order.
    calls: Arc<Mutex<Vec<RecordedCall>>>,
}

impl RecordingRunner {
    /// Wraps `inner`, starting with no recorded calls.
    fn new(inner: ScriptedRunner) -> Self {
        Self {
            inner,
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Records one call and delegates `run` to the scripted runner.
    fn note(&self, program: &str, captured: bool, had_deadline: bool) {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(RecordedCall {
                program: program.to_owned(),
                captured,
                had_deadline,
            });
    }

    /// Returns the calls recorded so far.
    fn recorded(&self) -> Vec<RecordedCall> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl CommandRunner for RecordingRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.note(program, false, false);
        self.inner.run(program, args)
    }

    fn run_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        self.note(program, false, true);
        self.inner.run_until(program, args, deadline)
    }

    fn run_captured(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.note(program, true, false);
        self.inner.run(program, args)
    }

    fn run_captured_until(
        &self,
        program: &str,
        args: &[OsString],
        deadline: Instant,
    ) -> Result<CommandOutput, SyncError> {
        self.note(program, true, true);
        self.inner.run_until(program, args, deadline)
    }
}

/// A capture-only streaming run returns the output and exit status.
#[rstest]
fn streaming_capture_only_run_returns_output_and_status() {
    let runner = StreamingCommandRunner::default();
    let output = runner
        .run_captured(
            "sh",
            &[
                OsString::from("-c"),
                OsString::from("printf out && printf err 1>&2; exit 7"),
            ],
        )
        .expect("the capture-only run should finish");

    assert_eq!(output.code, Some(7), "the exit status must be preserved");
    assert_eq!(output.stdout, "out");
    assert_eq!(output.stderr, "err");
}

/// A capture-only bounded run honours a deadline and stops the child.
#[rstest]
fn deadline_capture_only_run_uses_the_earliest_deadline() {
    let runner = DeadlineCommandRunner::new(Instant::now() + Duration::from_secs(30));
    let started = Instant::now();
    let result = runner.run_captured_until(
        "sh",
        &[OsString::from("-c"), OsString::from("sleep 30")],
        Instant::now() + Duration::from_millis(150),
    );

    assert!(
        matches!(result, Err(SyncError::DeadlineExceeded { .. })),
        "the supplied deadline must bound the call: {result:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the child must be stopped at the deadline, took {:?}",
        started.elapsed()
    );
}

/// A capture-only unbounded run is bounded by the runner's own deadline.
#[rstest]
fn deadline_capture_only_run_uses_its_own_deadline() {
    let runner = DeadlineCommandRunner::new(Instant::now() + Duration::from_millis(150));
    let started = Instant::now();
    let result = runner.run_captured("sh", &[OsString::from("-c"), OsString::from("sleep 30")]);

    assert!(
        matches!(result, Err(SyncError::DeadlineExceeded { .. })),
        "the runner deadline must bound the call: {result:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the child must be stopped at the deadline, took {:?}",
        started.elapsed()
    );
}

/// Collection workspace commands select the capture-only bounded path.
#[rstest]
fn collection_ssh_uses_the_capture_only_path(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let inner = ScriptedRunner::new();
    inner.push_success();
    let runner = RecordingRunner::new(inner);
    let syncer = Syncer::new(base_config, runner.clone()).expect("config should validate");
    let deadline = Instant::now() + Duration::from_secs(5);

    syncer
        .run_collection_command_until_with_env(
            &networking,
            &CollectionWorkspaceCommand {
                command: "true",
                deadline,
                root_identity: None,
            },
            &mockable::DefaultEnv,
        )
        .expect("the scripted call succeeds");

    let recorded = runner.recorded();
    assert_eq!(
        recorded.len(),
        1,
        "the collection call must be recorded once"
    );
    assert_eq!(
        recorded.first().map(|call| call.program.as_str()),
        Some("ssh"),
        "collection runs the SSH client"
    );
    assert!(
        recorded
            .first()
            .is_some_and(|call| call.captured && call.had_deadline),
        "collection must capture its SSH output under its deadline: {recorded:?}"
    );
}

/// Runs a capture-only command in the child process, whose streams the parent
/// inspects.
#[test]
fn capture_only_child() -> Result<(), String> {
    if std::env::var_os(CHILD_VARIABLE).is_none() {
        return Ok(());
    }
    let script = format!("printf {CAPTURED_STDOUT}; printf {CAPTURED_STDERR} 1>&2");
    let output = StreamingCommandRunner::default()
        .run_captured("sh", &[OsString::from("-c"), OsString::from(script)])
        .map_err(|error| format!("the capture-only run failed: {error}"))?;
    if output.stdout != CAPTURED_STDOUT || output.stderr != CAPTURED_STDERR {
        return Err(format!("the output was not captured: {output:?}"));
    }
    Ok(())
}

/// A capture-only run must not forward its output to the process streams.
///
/// The child runs the capture-only call in a separate test process; the parent
/// inspects the child's captured stdout and stderr and requires that neither
/// contains the text the captured command printed.
#[test]
fn capture_only_run_does_not_forward_to_the_process_streams() -> Result<(), String> {
    if std::env::var_os(CHILD_VARIABLE).is_some() {
        return Ok(());
    }
    let executable =
        std::env::current_exe().map_err(|error| format!("locating the test binary: {error}"))?;
    let output = std::process::Command::new(executable)
        .args(["--exact", CHILD_TEST, "--nocapture"])
        .env(CHILD_VARIABLE, "1")
        .output()
        .map_err(|error| format!("running the child test: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        return Err(format!(
            "the child failed ({}); stdout:\n{stdout}\nstderr:\n{stderr}",
            output.status
        ));
    }
    if !stdout.contains("1 passed") {
        return Err(format!(
            "the child ran no test, so it proved nothing: {}",
            stdout.trim()
        ));
    }
    for (stream, text) in [("stdout", &stdout), ("stderr", &stderr)] {
        for marker in [CAPTURED_STDOUT, CAPTURED_STDERR] {
            if text.contains(marker) {
                return Err(format!(
                    "capture-only output must not be forwarded to {stream}: {text}"
                ));
            }
        }
    }
    Ok(())
}
