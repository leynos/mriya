//! The fixed, quiet guest probe that supplies manifest host facts.
//!
//! The requested instance type is not the host that was handed over: a
//! provider can substitute hardware, and two runs of the same type can land on
//! different CPU models. The probe records what the guest says about itself,
//! and a probe failure is recorded rather than raised, because losing the
//! manifest would be worse than losing one optional section.
//!
//! Recording the failure instead of returning an error is a deliberate
//! boundary decision. [`HostProbe`] makes the boundary visible: its `facts`
//! hold whatever was read and its `error` carries a typed [`HostProbeError`]
//! that the run records as the manifest-safe diagnostic.
//!
//! The command text and its `/proc` and clock parsing live here, behind the
//! sync adapter, so the run layer only sees typed facts.

use mockable::{DefaultEnv, Env};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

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
    "{key=$1; sub(/^[ \\t]+/, \"\", $2); ",
    "if (key == \"Model name\" && !model) model=$2; ",
    "else if (key == \"Hardware\" && !hardware) hardware=$2; ",
    "else if (key == \"Vendor ID\" && !vendor) vendor=$2} ",
    "END {print (model ? model : (hardware ? hardware : vendor))}'); ",
    "printf 'cpu_model=%s\\n' \"$__mriya_cpu\"\n",
    "printf 'cpu_count=%s\\n' \"$(nproc 2>/dev/null || getconf _NPROCESSORS_ONLN 2>/dev/null)\"\n",
    "printf 'kernel=%s\\n' \"$(uname -r 2>/dev/null)\"\n",
    "printf 'architecture=%s\\n' \"$(uname -m 2>/dev/null)\"\n",
    "printf 'memory_kb=%s\\n' \"$(awk '/^MemTotal:/ {print $2; exit}' /proc/meminfo ",
    "2>/dev/null)\"\n",
    "printf 'utc_clock=%s\\n' \"$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null)\"\n",
);

/// Why a host probe produced no usable facts.
///
/// The probe is deliberately non-fatal so losing the manifest is never the
/// consequence of losing an optional host section. Keeping the failure as this
/// typed value makes that boundary explicit: the run records the reason and
/// continues, and only this module decides the wording.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HostProbeError {
    /// The probe command ran but did not exit successfully.
    Exited {
        /// Status the command reported, when one was available.
        status: Option<i32>,
    },
    /// The probe command succeeded but reported no usable facts.
    NoUsableFacts,
    /// The probe command could not run, with a redacted diagnostic.
    CouldNotRun(String),
}

impl std::fmt::Display for HostProbeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exited { status } => {
                let described =
                    status.map_or_else(|| String::from("no exit status"), |code| code.to_string());
                write!(formatter, "the host probe exited with status {described}")
            }
            Self::NoUsableFacts => formatter
                .write_str("the host probe exited successfully but reported no usable facts"),
            Self::CouldNotRun(message) => {
                write!(formatter, "the host probe could not run: {message}")
            }
        }
    }
}

/// The outcome of probing one guest.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HostProbe {
    /// The facts that could be read.
    pub facts: HostRecord,
    /// Why the probe failed or produced nothing, when it did.
    pub error: Option<HostProbeError>,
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
            let error = all_facts_absent(&facts).then_some(HostProbeError::NoUsableFacts);
            HostProbe { facts, error }
        }
        Ok(output) => HostProbe {
            facts: HostRecord::default(),
            error: Some(HostProbeError::Exited {
                status: output.exit_code,
            }),
        },
        Err(err) => HostProbe {
            facts: HostRecord::default(),
            error: Some(HostProbeError::CouldNotRun(describe_probe_error(&err))),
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
        // The refusal variant carries the configured SSH path too; report the
        // refusal without exposing a local path in the manifest.
        crate::sync::SyncError::DeadlineUnsupported { .. } => String::from(
            "the SSH client cannot honour a declared lifetime with the configured command runner",
        ),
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
        remote_utc_clock: None,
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
            "utc_clock" => facts.remote_utc_clock = parse_utc_clock(value),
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

/// Accepts a guest clock value only when it is a valid RFC 3339 timestamp.
///
/// A guest whose `date` prints an unexpected locale or error message must not
/// turn that text into a timestamp in the manifest, so anything that does not
/// parse is recorded as absent rather than copied verbatim.
fn parse_utc_clock(value: &str) -> Option<String> {
    OffsetDateTime::parse(value, &Rfc3339)
        .ok()
        .map(|_| value.to_owned())
}

/// Reports whether every fact except the error text is absent.
const fn all_facts_absent(facts: &HostRecord) -> bool {
    facts.cpu_model.is_none()
        && facts.cpu_count.is_none()
        && facts.kernel.is_none()
        && facts.architecture.is_none()
        && facts.memory_bytes.is_none()
        && facts.remote_utc_clock.is_none()
}

#[cfg(test)]
#[path = "host_probe_tests.rs"]
mod tests;
