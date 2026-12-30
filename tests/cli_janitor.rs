//! Behavioural tests for the `mriya-janitor` binary.
//!
//! The binary is built without features and run against a closed loopback
//! proxy port, so a production sweep fails fast without reaching Scaleway and
//! the process status and printed report are the ones an operator sees.

#[path = "common/janitor_binary.rs"]
mod janitor_binary;

/// A single production sweep that cannot reach the provider exits non-zero
/// and reports each listing failure.
#[test]
fn a_single_production_sweep_reports_a_failure_and_exits_nonzero() {
    let sweep =
        janitor_binary::OfflineSweep::start("0").expect("the janitor binary should be built");
    let (status, stdout, stderr) = sweep.run();

    assert_eq!(
        status, 1,
        "an unclean sweep should exit 1; stderr: {stderr}"
    );
    assert!(
        stdout.contains("production sweep complete: swept_runs=0"),
        "the sweep should print its report: {stdout}"
    );
    assert!(
        stdout.contains("failure: listing servers"),
        "the report should name the listing failure: {stdout}"
    );
    assert!(
        stderr.contains("production sweep left"),
        "the binary should summarize the residual causes: {stderr}"
    );
}

/// The interval loop repeats a sweep at least once before the process is
/// stopped, proving the repeating mode is wired to the binary's interval flag.
#[cfg(unix)]
#[test]
fn an_interval_sweep_repeats_until_interrupted() {
    use std::{
        io::Read as _,
        process::Stdio,
        time::{Duration, Instant},
    };

    let sweep =
        janitor_binary::OfflineSweep::start("1").expect("the janitor binary should be built");
    let (mut command, dirs) = sweep.into_command();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the janitor loop process spawns");
    let started = Instant::now();
    let mut seen = String::new();
    let mut buffer = [0_u8; 4096];
    let mut stdout = child.stdout.take().expect("stdout is piped");
    while started.elapsed() < Duration::from_secs(10) {
        match stdout.read(&mut buffer) {
            Ok(count) if count > 0 => {
                seen.push_str(&String::from_utf8_lossy(
                    buffer.get(..count).unwrap_or_default(),
                ));
                if seen.matches("production sweep complete").count() >= 2 {
                    break;
                }
            }
            Ok(_) | Err(_) => break,
        }
    }
    let _killed = child.kill();
    let _waited = child.wait();
    drop(dirs);
    assert!(
        seen.matches("production sweep complete").count() >= 2,
        "the interval loop should repeat its sweep; output: {seen}"
    );
}
