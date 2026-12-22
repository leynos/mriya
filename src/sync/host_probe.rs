//! The fixed, quiet guest probe that supplies manifest host facts.
//!
//! The requested instance type is not the host that was handed over: a
//! provider can substitute hardware, and two runs of the same type can land on
//! different CPU models. The probe records what the guest says about itself,
//! and a probe failure is recorded rather than raised, because losing the
//! manifest would be worse than losing one optional section.
//!
//! The command text and its `/proc` parsing live here, behind the sync
//! adapter, so the run layer only sees typed facts.

use mockable::{DefaultEnv, Env};

use super::{CommandRunner, Syncer};
use crate::{backend::InstanceNetworking, provenance::HostRecord};

/// The single probe command every run sends.
///
/// The command is fixed rather than caller-supplied so two manifests describe
/// the same facts. Every line is best-effort: a missing file or tool prints an
/// empty value rather than failing the probe.
pub const HOST_PROBE_COMMAND: &str = concat!(
    "__mriya_cpu=$(awk -F: '/^(model name|Hardware)/ {sub(/^[ \\t]+/, \"\", $2); ",
    "print $2; exit}' /proc/cpuinfo 2>/dev/null); ",
    "[ -n \"$__mriya_cpu\" ] || __mriya_cpu=$(lscpu 2>/dev/null | ",
    "awk -F: '/^(Model name|Hardware|Vendor ID)/ ",
    "{sub(/^[ \\t]+/, \"\", $2); print $2; exit}'); ",
    "printf 'cpu_model=%s\\n' \"$__mriya_cpu\"\n",
    "printf 'cpu_count=%s\\n' \"$(nproc 2>/dev/null || getconf _NPROCESSORS_ONLN 2>/dev/null)\"\n",
    "printf 'kernel=%s\\n' \"$(uname -r 2>/dev/null)\"\n",
    "printf 'architecture=%s\\n' \"$(uname -m 2>/dev/null)\"\n",
    "printf 'memory_kb=%s\\n' \"$(awk '/^MemTotal:/ {print $2; exit}' /proc/meminfo ",
    "2>/dev/null)\"\n",
);

/// The outcome of probing one guest.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HostProbe {
    /// The facts that could be read.
    pub facts: HostRecord,
    /// Why the probe failed or produced nothing, when it did.
    pub error: Option<String>,
}

/// Runs the host probe and records either its facts or its failure.
///
/// # Errors
///
/// This function never returns an error: a probe failure is part of the record.
/// The caller stores [`HostProbe::error`] and continues the run.
///
/// # Examples
///
/// ```ignore
/// let probe = probe_host(&syncer, &networking);
/// manifest.host = Some(probe.facts);
/// ```
pub fn probe_host<R: CommandRunner>(
    syncer: &Syncer<R>,
    networking: &InstanceNetworking,
) -> HostProbe {
    probe_host_with_env(syncer, networking, &DefaultEnv)
}

/// Runs the host probe, reading `HOME` from `env` for the SSH identity.
///
/// # Errors
///
/// This function never returns an error: a probe failure is part of the record.
pub fn probe_host_with_env<R: CommandRunner>(
    syncer: &Syncer<R>,
    networking: &InstanceNetworking,
    env: &(impl Env + ?Sized),
) -> HostProbe {
    match syncer.run_remote_raw_captured_with_env(networking, HOST_PROBE_COMMAND, env) {
        Ok(output) if output.exit_code == Some(0) => {
            let facts = parse_host_probe(&output.stdout);
            let error = all_facts_absent(&facts).then(|| {
                String::from("the host probe exited successfully but reported no usable facts")
            });
            HostProbe { facts, error }
        }
        Ok(output) => HostProbe {
            facts: HostRecord::default(),
            error: Some(describe_failure(&output)),
        },
        Err(err) => HostProbe {
            facts: HostRecord::default(),
            error: Some(format!(
                "the host probe could not run: {}",
                describe_probe_error(&err)
            )),
        },
    }
}

/// Describes a probe that could not start without leaking a configured path.
fn describe_probe_error(err: &crate::sync::SyncError) -> String {
    match err {
        crate::sync::SyncError::HomeUnavailable { .. } => String::from(
            "cannot expand the SSH identity file: HOME is unavailable or not valid UTF-8",
        ),
        // A spawn failure names the configured `ssh_bin` path, which is not
        // part of the run's identity. Keep the OS message and drop the path.
        crate::sync::SyncError::Spawn { message, .. } => {
            format!("the SSH client could not be started: {message}")
        }
        // A deadline stop also names the configured `ssh_bin` path, so the
        // diagnostic keeps the lifetime and stop context without it.
        crate::sync::SyncError::DeadlineExceeded { stop_note, .. } => {
            format!(
                "the SSH client was stopped because the attempt reached its declared lifetime{stop_note}"
            )
        }
        other => other.to_string(),
    }
}

/// Parses probe output, ignoring unknown keys and unparsable values.
///
/// For example, `cpu_count=not-a-number` leaves the count absent rather than
/// failing the whole probe.
#[must_use]
pub fn parse_host_probe(output: &str) -> HostRecord {
    let mut facts = HostRecord {
        cpu_model: None,
        cpu_count: None,
        kernel: None,
        architecture: None,
        memory_bytes: None,
        probe_error: None,
    };

    for line in output.lines() {
        let Some((key, raw_value)) = line.split_once('=') else {
            continue;
        };
        let value = raw_value.trim();
        if value.is_empty() {
            continue;
        }
        match key.trim() {
            "cpu_model" => facts.cpu_model = Some(value.to_owned()),
            "cpu_count" => facts.cpu_count = value.parse::<u32>().ok(),
            "kernel" => facts.kernel = Some(value.to_owned()),
            "architecture" => facts.architecture = Some(value.to_owned()),
            "memory_kb" => facts.memory_bytes = parse_kib_bytes(value),
            _ => {}
        }
    }

    // An arm64 guest has no `model name` line and may have no `Hardware`
    // line either. The field must then say that the model is unknown rather
    // than leaving the manifest to imply no probe ran.
    if facts.cpu_model.is_none() && !all_facts_absent(&facts) {
        facts.cpu_model = Some(String::from("unknown"));
    }

    facts
}

/// Converts a `MemTotal` value in kibibytes to bytes, tolerating the `kB`
/// suffix and acknowledging the guest's own rounding.
fn parse_kib_bytes(value: &str) -> Option<u64> {
    let number = value.split_whitespace().next()?;
    let kib = number.parse::<u64>().ok()?;
    kib.checked_mul(1024)
}

/// Reports whether every fact except the error text is absent.
const fn all_facts_absent(facts: &HostRecord) -> bool {
    facts.cpu_model.is_none()
        && facts.cpu_count.is_none()
        && facts.kernel.is_none()
        && facts.architecture.is_none()
        && facts.memory_bytes.is_none()
}

/// Describes a probe that ran but did not exit zero.
///
/// The guest's stderr is deliberately excluded: the manifest must not carry
/// command output, and the status is enough to explain the missing facts.
fn describe_failure(output: &crate::sync::RemoteCommandOutput) -> String {
    let status = output
        .exit_code
        .map_or_else(|| String::from("no exit status"), |code| code.to_string());
    format!("the host probe exited with status {status}")
}

#[cfg(test)]
mod tests {
    //! Probe parsing and quiet execution.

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
            "memory_kb=16384000 kB\n"
        ));

        assert_eq!(facts.cpu_model.as_deref(), Some("AMD EPYC 7B12"));
        assert_eq!(facts.cpu_count, Some(8));
        assert_eq!(facts.kernel.as_deref(), Some("6.8.0-45-generic"));
        assert_eq!(facts.architecture.as_deref(), Some("x86_64"));
        assert_eq!(facts.memory_bytes, Some(16_384_000 * 1024));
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
    /// `lscpu` shim that prints `lscpu_output`.
    #[cfg(unix)]
    fn run_cpu_lookup(cpuinfo: &str, lscpu_output: &str) -> String {
        use std::io::Write as _;

        use cap_std::{ambient_authority, fs::PermissionsExt as _, fs_utf8::Dir};

        let dir = tempfile::tempdir().expect("a temporary directory");
        let root = Dir::open_ambient_dir(
            camino::Utf8Path::from_path(dir.path()).expect("the fixture path is UTF-8"),
            ambient_authority(),
        )
        .expect("the fixture directory");
        let cpuinfo_path = dir.path().join("cpuinfo");
        let mut file = root.create("cpuinfo").expect("the cpuinfo file");
        file.write_all(cpuinfo.as_bytes())
            .expect("the cpuinfo contents");
        root.create_dir("bin").expect("the shim directory");
        let mut shim = root.create("bin/lscpu").expect("the lscpu shim");
        shim.write_all(format!("#!/bin/sh\nprintf '%s\\n' '{lscpu_output}'\n").as_bytes())
            .expect("the shim contents");
        root.set_permissions("bin/lscpu", cap_std::fs::Permissions::from_mode(0o755))
            .expect("the shim mode");

        let script =
            HOST_PROBE_COMMAND.replace("/proc/cpuinfo", &cpuinfo_path.display().to_string());
        let mut paths = vec![dir.path().join("bin")];
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .env("PATH", std::env::join_paths(paths).expect("the PATH"))
            .output()
            .expect("the probe shell should start");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    #[cfg(unix)]
    #[test]
    fn the_cpu_model_lookup_prefers_cpuinfo_and_falls_back_when_empty() {
        let from_cpuinfo =
            run_cpu_lookup("model name\t: Primary CPU\n", "Model name: Fallback CPU");
        assert!(
            from_cpuinfo.contains("cpu_model=Primary CPU"),
            "{from_cpuinfo}"
        );
        let from_lscpu = run_cpu_lookup("processor\t: 0\n", "Model name: Fallback CPU");
        assert!(
            from_lscpu.contains("cpu_model=Fallback CPU"),
            "{from_lscpu}"
        );
    }

    #[test]
    fn unparsable_and_unknown_values_are_ignored() {
        let facts = parse_host_probe(concat!(
            "cpu_count=not-a-number\n",
            "memory_kb=\n",
            "unexpected=value\n",
            "kernel=6.8.0\n"
        ));

        assert_eq!(facts.cpu_count, None);
        assert_eq!(facts.memory_bytes, None);
        assert_eq!(facts.kernel.as_deref(), Some("6.8.0"));
    }

    #[test]
    fn a_successful_probe_is_captured_quietly() {
        let runner = ScriptedRunner::new();
        runner.push_output(
            Some(0),
            "cpu_model=Test CPU\ncpu_count=4\nkernel=6.1\narchitecture=x86_64\nmemory_kb=1024\n",
            "",
        );
        let syncer = Syncer::new(sync_config(), runner.clone()).expect("syncer");
        let probe = probe_host(&syncer, &networking());

        assert_eq!(probe.facts.cpu_model.as_deref(), Some("Test CPU"));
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

    #[test]
    fn a_probe_stopped_at_its_deadline_keeps_the_ssh_path_out_of_the_diagnostic() {
        let err = crate::sync::SyncError::DeadlineExceeded {
            program: String::from("/opt/private/ssh"),
            stop_note: String::new(),
        };

        let described = describe_probe_error(&err);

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
    fn a_failed_probe_is_recorded_without_failing_the_run() {
        let runner = ScriptedRunner::new();
        runner.push_output(Some(1), "", "probe unavailable");
        let syncer = Syncer::new(sync_config(), runner).expect("syncer");

        let probe = probe_host(&syncer, &networking());

        assert!(probe.facts.cpu_model.is_none());
        let error = probe.error.expect("the probe failure");
        assert!(error.contains("status 1"), "{error}");
        assert!(
            !error.contains("probe unavailable"),
            "command output must stay out of the manifest: {error}"
        );
    }
}
