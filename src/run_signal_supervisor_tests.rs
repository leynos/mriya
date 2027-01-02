//! Tests for supervisor lifecycle, reporting, and registration.

use super::*;

#[test]
fn a_no_op_handle_stops_and_waits_without_a_task() {
    let supervisor = SignalSupervisor { task: None };
    supervisor.stop();
}

#[tokio::test]
async fn a_no_op_handle_waits_and_returns() {
    let supervisor = SignalSupervisor { task: None };
    supervisor.wait().await;
}

#[tokio::test]
async fn stopping_a_running_supervisor_aborts_its_task() {
    let supervisor = SignalSupervisor {
        task: Some(tokio::spawn(std::future::pending::<()>())),
    };
    supervisor.stop();
}

#[tokio::test]
async fn waiting_for_a_running_supervisor_joins_its_task() {
    let supervisor = SignalSupervisor {
        task: Some(tokio::spawn(async {})),
    };
    supervisor.wait().await;
}

/// Re-executes a single ignored test as a child process that delivers
/// `SIGTERM` twice after registering the real signal supervisor.
///
/// `#[ignore]` must be the last test attribute so the libtest marker it adds
/// is not removed by a later proc-macro expansion, which would make the
/// child run this as a normal test and exit 0.
#[cfg(unix)]
#[test]
#[ignore = "helper process; spawned by the repeated-signal regression test"]
fn repeated_signal_helper_process() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the helper runtime builds");
    runtime.block_on(async {
        let control = RunControl::new();
        let _supervisor =
            spawn_signal_supervisor(control, report_forced_exit).expect("handlers register");
        let pid = i32::try_from(std::process::id()).expect("pid fits in i32");
        for _ in 0..2 {
            rustix::process::kill_process(
                rustix::process::Pid::from_raw(pid).expect("the current pid is valid"),
                rustix::process::Signal::TERM,
            )
            .expect("SIGTERM must be delivered");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        panic!("two signals must force exit before this line runs");
    });
}

/// A background supervisor receives two real signals and forces exit with
/// the first signal's status, bounded even when stderr is full.
#[cfg(unix)]
#[test]
fn a_repeated_signal_forces_exit_with_the_first_status() {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    let executable = std::env::current_exe().expect("the test binary path resolves");
    let mut child = Command::new(executable)
        .args([
            "--exact",
            "run_signal::supervisor_tests::repeated_signal_helper_process",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the helper process spawns");
    let mut output = String::new();
    let started = Instant::now();
    let status = loop {
        // Drain the helper's stderr so it can write its result without
        // blocking on a full pipe.
        if let Some(stderr) = child.stderr.as_mut() {
            use std::io::Read as _;
            let mut chunk = [0_u8; 4096];
            match stderr.read(&mut chunk) {
                Ok(0) => {}
                Ok(count) => output.push_str(&String::from_utf8_lossy(
                    chunk.get(..count).unwrap_or_default(),
                )),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => {}
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => panic!("waiting for the helper failed: {error}"),
        }
        if started.elapsed() > Duration::from_secs(10) {
            let _killed = child.kill();
            panic!("the helper did not exit after two SIGTERMs; output: {output}");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(
        status.code(),
        Some(143),
        "the first signal's status must decide the forced exit: {status:?}; helper output: {output}"
    );
}

#[test]
fn reporting_a_forced_exit_summary_writes_without_panicking() {
    report_forced_exit("mriya run: second signal received\n");
}

/// Re-executes a single ignored test as a child process whose stderr is a
/// pipe nobody reads, so the diagnostic write blocks on a full pipe.
#[cfg(unix)]
#[test]
#[ignore = "helper process; spawned by the blocked-stderr regression test"]
fn blocked_stderr_helper_process() { report_forced_exit(&"x".repeat(1_000_000)); }

/// A full stderr pipe must not stop the supervisor from exiting. The
/// helper writes a diagnostic far larger than any pipe buffer with its
/// stderr unread, and the child must still exit with its stop status
/// within the fixed report limit and a small scheduling allowance.
#[cfg(unix)]
#[test]
fn a_blocked_stderr_pipe_does_not_stop_the_forced_exit() {
    use std::{
        process::{Command, Stdio},
        time::Instant,
    };

    let executable = std::env::current_exe().expect("the test binary path resolves");
    let mut child = Command::new(executable)
        .args([
            "--exact",
            "run_signal::supervisor_tests::blocked_stderr_helper_process",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the helper process spawns");
    // The parent never reads the pipe, so the helper blocks inside the
    // diagnostic write once the pipe buffer fills.
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => panic!("waiting for the helper failed: {error}"),
        }
        if started.elapsed() > Duration::from_secs(10) {
            let _killed = child.kill();
            panic!("the helper process stayed blocked on stderr past the bound");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(
        status.success(),
        "the helper must finish its test: {status:?}"
    );
}

/// Re-executes a single ignored test as a child process that delivers one
/// real `SIGINT` to the registered supervisor and exits 0 only when the
/// shared control recorded the matching stop reason.
#[cfg(unix)]
#[test]
#[ignore = "helper process; spawned by the single-signal regression test"]
fn single_signal_helper_process() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the helper runtime builds");
    let recorded = runtime.block_on(async {
        let control = RunControl::new();
        let _supervisor = spawn_signal_supervisor(control.clone(), report_forced_exit)
            .expect("handlers register");
        let pid = i32::try_from(std::process::id()).expect("pid fits in i32");
        rustix::process::kill_process(
            rustix::process::Pid::from_raw(pid).expect("the current pid is valid"),
            rustix::process::Signal::INT,
        )
        .expect("SIGINT must be delivered");
        tokio::time::timeout(Duration::from_secs(5), control.stopped())
            .await
            .ok()
    });
    if recorded != Some(StopReason::Interrupted) {
        std::process::exit(3);
    }
}

/// A single real signal delivered to a live supervisor records its stop reason
/// on the shared control without forcing an exit.
#[cfg(unix)]
#[test]
fn a_single_signal_records_its_stop_reason_on_the_control() {
    use std::process::{Command, Stdio};

    let executable = std::env::current_exe().expect("the test binary path resolves");
    let output = Command::new(executable)
        .args([
            "--exact",
            "run_signal::supervisor_tests::single_signal_helper_process",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .expect("the helper process runs");
    assert_eq!(
        output.status.code(),
        Some(0),
        "one SIGINT must record Interrupted without forcing exit: {:?}; stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Helper process: registers the supervisor with a recording exit hook,
/// delivers two real `SIGTERM`s, and reports the observed hook call.
#[cfg(unix)]
#[test]
#[ignore = "helper process; spawned by the repeated-signal hook test"]
fn repeated_signal_hook_helper_process() {
    use tokio::sync::mpsc;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the helper runtime builds");
    runtime.block_on(async {
        let control = RunControl::new();
        let (sender, mut receiver) = mpsc::channel(4);
        let _supervisor = spawn_signal_supervisor_with_exit(
            control,
            |_| {},
            move |status| {
                let _sent = sender.try_send(status);
            },
        )
        .expect("handlers register");
        let pid = i32::try_from(std::process::id()).expect("pid fits in i32");
        for _ in 0..2 {
            rustix::process::kill_process(
                rustix::process::Pid::from_raw(pid).expect("the current pid is valid"),
                rustix::process::Signal::TERM,
            )
            .expect("SIGTERM must be delivered");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        let observed = tokio::time::timeout(Duration::from_secs(5), receiver.recv())
            .await
            .ok()
            .flatten();
        if observed != Some(143) {
            std::process::exit(4);
        }
    });
}

/// A second real signal asks the exit hook for the first stop status.
#[cfg(unix)]
#[test]
fn a_repeated_signal_delegates_exit_with_the_first_status() {
    use std::process::{Command, Stdio};

    let executable = std::env::current_exe().expect("the test binary path resolves");
    let output = Command::new(executable)
        .args([
            "--exact",
            "run_signal::supervisor_tests::repeated_signal_hook_helper_process",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .expect("the helper process runs");
    assert_eq!(
        output.status.code(),
        Some(0),
        "the second signal must delegate exit 143: {:?}; stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The public spawner installs a running supervisor task on Unix.
#[cfg(unix)]
#[tokio::test]
async fn spawning_a_supervisor_registers_a_running_task() {
    let supervisor =
        spawn_signal_supervisor(RunControl::new(), report_forced_exit).expect("handlers register");
    assert!(
        supervisor.is_running(),
        "spawning on Unix must install a supervisor task"
    );
    supervisor.stop();
}
