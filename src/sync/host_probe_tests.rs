//! Tests for the quiet guest host probe.
//!
//! These unit tests exercise `src/sync/host_probe.rs` and the parsing of the
//! fixed guest probe command. They verify that host facts survive missing or
//! malformed fields, that probe errors are described without leaking paths,
//! and that a failed probe is recorded rather than raised.

use std::net::{IpAddr, Ipv4Addr};

use super::{HOST_PROBE_COMMAND, describe_probe_error, parse_host_probe, probe_host};
use crate::{
    backend::InstanceNetworking,
    sync::{SyncConfig, Syncer},
    test_support::ScriptedRunner,
};

/// A validated sync configuration pointed at the scripted runner.
fn sync_config() -> SyncConfig {
    SyncConfig {
        rsync_bin: String::from("rsync"),
        ssh_bin: String::from("ssh"),
        ssh_user: String::from("ubuntu"),
        remote_path: String::from("/remote/project"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: true,
        create_cache_directories: true,
    }
}

fn networking() -> InstanceNetworking {
    InstanceNetworking {
        public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        ssh_port: 22,
    }
}

#[test]
fn every_reported_fact_is_parsed() {
    let facts = parse_host_probe(concat!(
        "cpu_model=AMD EPYC 7B12\n",
        "cpu_count=8\n",
        "kernel=6.8.0-45-generic\n",
        "architecture=x86_64\n",
        "memory_kb=16384000 kB\n",
        "utc_clock=2026-12-24T15:00:00Z\n"
    ));

    assert_eq!(facts.cpu_model.as_deref(), Some("AMD EPYC 7B12"));
    assert_eq!(facts.cpu_count, Some(8));
    assert_eq!(facts.kernel.as_deref(), Some("6.8.0-45-generic"));
    assert_eq!(facts.architecture.as_deref(), Some("x86_64"));
    assert_eq!(facts.memory_bytes, Some(16_384_000 * 1024));
    assert_eq!(
        facts.remote_utc_clock.as_deref(),
        Some("2026-12-24T15:00:00Z")
    );
}

#[test]
fn a_guest_clock_that_is_not_rfc3339_is_recorded_as_absent() {
    let facts = parse_host_probe(concat!(
        "kernel=6.8.0\n",
        "utc_clock=Thu Dec 24 15:00:00 UTC 2026\n"
    ));

    assert_eq!(facts.remote_utc_clock, None);
    assert_eq!(facts.kernel.as_deref(), Some("6.8.0"));
}

#[test]
fn the_probe_command_asks_the_guest_for_its_utc_clock() {
    assert!(
        HOST_PROBE_COMMAND.contains("date -u +%Y-%m-%dT%H:%M:%SZ"),
        "the guest UTC clock is one of the planned host facts"
    );
}

#[test]
fn an_arm64_guest_without_a_model_line_records_an_explicit_unknown() {
    let facts = parse_host_probe(concat!(
        "cpu_count=8\n",
        "kernel=6.8.0-45-generic\n",
        "architecture=aarch64\n",
        "memory_kb=16384000 kB\n"
    ));

    assert_eq!(facts.cpu_model.as_deref(), Some("unknown"));
}

/// Runs the shipped probe lookup against a fixture `cpuinfo` file and an
/// `lscpu` stand-in that prints `lscpu_output`.
///
/// The stand-in is an inline `printf` rather than an executable script in
/// the temporary directory: a hosted runner can mount that directory
/// `noexec`, and shells then skip the script and fall through to a real
/// `lscpu` on `PATH`, hiding what the fallback parsed.
#[cfg(unix)]
fn run_cpu_lookup(cpuinfo: &str, lscpu_output: &str) -> String {
    use std::io::Write as _;

    use cap_std::{ambient_authority, fs_utf8::Dir};

    let dir = tempfile::tempdir().expect("a temporary directory");
    let root = Dir::open_ambient_dir(
        camino::Utf8Path::from_path(dir.path()).expect("the fixture path is UTF-8"),
        ambient_authority(),
    )
    .expect("the fixture directory");
    let cpuinfo_dir = dir.path().join("probe dir");
    root.create_dir("probe dir")
        .expect("the spaced probe directory");
    let nested = Dir::open_ambient_dir(
        camino::Utf8Path::from_path(&cpuinfo_dir).expect("the nested fixture path is UTF-8"),
        ambient_authority(),
    )
    .expect("the spaced probe directory should open");
    let cpuinfo_path = cpuinfo_dir.join("cpuinfo");
    let mut file = nested.create("cpuinfo").expect("the cpuinfo file");
    file.write_all(cpuinfo.as_bytes())
        .expect("the cpuinfo contents");
    let stand_in = format!(
        "printf '%s\\n' {}",
        shell_escape::unix::escape(lscpu_output.into())
    );
    let escaped_cpuinfo = shell_escape::unix::escape(
        camino::Utf8Path::from_path(&cpuinfo_path)
            .expect("the fixture path is UTF-8")
            .as_str()
            .into(),
    );
    let script = HOST_PROBE_COMMAND
        .replace("/proc/cpuinfo", &escaped_cpuinfo)
        .replace("lscpu 2>/dev/null", &stand_in);
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg(script)
        .output()
        .expect("the probe shell should start");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[cfg(unix)]
#[test]
fn the_cpu_model_lookup_prefers_cpuinfo_and_falls_back_when_empty() {
    let from_cpuinfo = run_cpu_lookup("model name\t: Primary CPU\n", "Model name: Fallback CPU");
    assert!(
        from_cpuinfo.contains("cpu_model=Primary CPU"),
        "{from_cpuinfo}"
    );
    let from_lscpu = run_cpu_lookup("processor\t: 0\n", "Model name: Fallback CPU");
    assert!(
        from_lscpu.contains("cpu_model=Fallback CPU"),
        "{from_lscpu}"
    );
    let model_after_vendor = run_cpu_lookup(
        "processor\t: 0\n",
        "Vendor ID: ARM\nModel name: Neoverse-N1",
    );
    assert!(
        model_after_vendor.contains("cpu_model=Neoverse-N1"),
        "the model must win over the vendor regardless of line order: {model_after_vendor}"
    );
    let hardware_fallback = run_cpu_lookup("processor\t: 0\n", "Hardware: BCM2835");
    assert!(
        hardware_fallback.contains("cpu_model=BCM2835"),
        "{hardware_fallback}"
    );
}

#[test]
fn unparsable_and_unknown_values_are_ignored() {
    let facts = parse_host_probe(concat!(
        "cpu_count=not-a-number\n",
        "memory_kb=\n",
        "utc_clock=\n",
        "unexpected=value\n",
        "kernel=6.8.0\n"
    ));

    assert_eq!(facts.cpu_count, None);
    assert_eq!(facts.memory_bytes, None);
    assert_eq!(facts.remote_utc_clock, None);
    assert_eq!(facts.kernel.as_deref(), Some("6.8.0"));
}

#[test]
fn a_successful_probe_is_captured_quietly() {
    let runner = ScriptedRunner::new();
    runner.push_output(
        Some(0),
        concat!(
            "cpu_model=Test CPU\ncpu_count=4\nkernel=6.1\narchitecture=x86_64\n",
            "memory_kb=1024\nutc_clock=2026-12-24T15:00:00Z\n"
        ),
        "",
    );
    let syncer = Syncer::new(sync_config(), runner.clone()).expect("syncer");
    let probe = probe_host(&syncer, &networking());

    assert_eq!(probe.facts.cpu_model.as_deref(), Some("Test CPU"));
    assert_eq!(
        probe.facts.remote_utc_clock.as_deref(),
        Some("2026-12-24T15:00:00Z")
    );
    assert!(probe.error.is_none());
    let invocation = runner
        .invocations()
        .into_iter()
        .next()
        .expect("the probe invocation");
    assert_eq!(invocation.program, "ssh");
    assert!(
        invocation
            .args
            .last()
            .is_some_and(|arg| arg.to_string_lossy() == HOST_PROBE_COMMAND)
    );
}

/// Asserts a probe diagnostic names the lifetime stop without the SSH path.
fn assert_redacted_lifetime_diagnostic(described: &str) {
    assert!(
        !described.contains("/opt/private/ssh"),
        "the configured SSH path must stay out of the manifest: {described}"
    );
    assert!(
        described.contains("declared lifetime"),
        "the diagnostic should name the lifetime stop: {described}"
    );
}

#[test]
fn a_probe_stopped_at_its_deadline_keeps_the_ssh_path_out_of_the_diagnostic() {
    let err = crate::sync::SyncError::DeadlineExceeded {
        program: String::from("/opt/private/ssh"),
        stop_note: String::new(),
    };

    assert_redacted_lifetime_diagnostic(&describe_probe_error(&err));
}

#[test]
fn a_probe_refused_for_deadline_support_redacts_the_ssh_path() {
    let err = crate::sync::SyncError::DeadlineUnsupported {
        program: String::from("/opt/private/ssh"),
    };

    assert_redacted_lifetime_diagnostic(&describe_probe_error(&err));
}

#[test]
fn a_failed_probe_is_recorded_without_failing_the_run() {
    let runner = ScriptedRunner::new();
    runner.push_output(Some(1), "", "probe unavailable");
    let syncer = Syncer::new(sync_config(), runner).expect("syncer");

    let probe = probe_host(&syncer, &networking());

    assert!(probe.facts.cpu_model.is_none());
    let error = probe.error.expect("the probe failure");
    let message = error.to_string();
    assert!(message.contains("status 1"), "{message}");
    assert!(
        !message.contains("probe unavailable"),
        "command output must stay out of the manifest: {message}"
    );
}
