//! Remote command wrapping, including optional cache routing.
//!
//! The sync module needs to run remote commands in a predictable working
//! directory and, when a persistent cache volume is mounted, route build caches
//! into that volume. This module centralizes the string-building logic so the
//! top-level sync module remains focused on orchestration.

use std::time::{Duration, Instant};

use camino::Utf8Path;
use shell_escape::unix::escape;

use super::SyncConfig;
use crate::provenance::SourceEnvironment;

/// Subdirectories created under the cache volume mount point.
///
/// These paths correspond to the environment variables exported by the cache
/// routing preamble. Creating them eagerly after mount ensures language
/// toolchains can write immediately without failing due to missing
/// directories.
pub const CACHE_SUBDIRECTORIES: &[&str] = &[
    "cargo",
    "rustup",
    "target",
    "go/pkg/mod",
    "go/build-cache",
    "pip/cache",
    "npm/cache",
    "yarn/cache",
    "pnpm/store",
];

/// Builds a remote command string with an optional cache routing preamble.
///
/// The remote path is shell-escaped, cache exports are prepended when enabled,
/// and the user command is wrapped with a directory change.
/// Builds a remote command with optional source exports before the directory
/// change.
///
/// The exports are the three `MRIYA_SOURCE_*` values. Passing `None` keeps the
/// command byte-for-byte what an ordinary run always sent.
pub(crate) fn build_remote_command_with_env(
    config: &SyncConfig,
    environment: Option<&SourceEnvironment>,
    remote_command: &str,
) -> String {
    let escaped_path = escape(config.remote_path.as_str().into());
    let environment_preamble = environment.map_or_else(String::new, SourceEnvironment::exports);
    let cache_preamble = cache_routing_preamble(config, None);
    format!("{environment_preamble}{cache_preamble}cd {escaped_path} && {remote_command}")
}

/// Builds a remote command for one comparison arm.
///
/// The command changes into the arm's own directory and, when cache routing is
/// active, overrides `CARGO_TARGET_DIR` with a path unique to the arm. The rest
/// of the cache exports are shared, so the comparison records that the arms
/// share a cache except for the target directory.
/// The inputs for one comparison arm's remote command.
#[derive(Clone, Copy)]
pub(crate) struct ArmCommand<'a> {
    /// The arm's own remote directory.
    pub(crate) arm_dir: &'a Utf8Path,
    /// The arm-scoped Cargo target directory.
    pub(crate) target_dir: &'a Utf8Path,
    /// The three source exports, when a manifest is being recorded.
    pub(crate) environment: Option<&'a SourceEnvironment>,
    /// The command to run inside the arm directory.
    pub(crate) remote_command: &'a str,
}

/// Builds a remote command for one comparison arm.
pub(crate) fn build_arm_command(config: &SyncConfig, command: ArmCommand<'_>) -> String {
    let escaped_dir = escape(command.arm_dir.as_str().into());
    let cache_preamble = cache_routing_preamble(config, Some(command.target_dir.as_str()));
    let environment_preamble = command
        .environment
        .map_or_else(String::new, SourceEnvironment::exports);
    format!(
        "{environment_preamble}{cache_preamble}cd {escaped_dir} && {remote}",
        remote = command.remote_command
    )
}

/// The exit status the bounded wrapper reports when *it* stopped the workload.
///
/// The wrapper writes the workload's own status to a marker file before it
/// exits, so a workload that chooses any status, including this one, is still
/// recorded as the workload's status. Only a timeout that killed the wrapper's
/// shell leaves no status file; that case is reported as this status plus a
/// nonce marker on standard error, which the caller checks against the nonce
/// it generated.
pub(crate) const WRAPPER_TIMEOUT_EXIT_STATUS: i32 = 251;

/// The prefix of the standard-error line the bounded wrapper prints.
///
/// The status alone would collide with a workload that chooses the same
/// number, and so would fixed text a workload could copy. Each wrapper is
/// therefore given a random nonce, which it prints only on its own exit path;
/// the nonce is not part of the workload's command text, so a workload cannot
/// print it. The caller compares the marker it generated with the command it
/// sent and trusts only the wrapper's own channel.
pub(crate) const DEADLINE_MARKER_PREFIX: &str = "mriya: command lifetime exceeded ";

/// The prefix of the wrapper's own failure marker.
pub(crate) const WRAPPER_FAILURE_MARKER_PREFIX: &str = "mriya: deadline wrapper failed ";

/// The wrapper result a built command can produce, with its marker nonces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WrapperChannel {
    /// The command text to send.
    pub(crate) command: String,
    /// The exact marker line a deadline stop prints.
    pub(crate) deadline_marker: String,
    /// The exact marker line a wrapper failure prints.
    pub(crate) failure_marker: String,
}

/// The exit status and standard error of one command.
#[derive(Clone, Copy)]
pub struct CommandResult<'a> {
    /// Exit status, when the process reported one.
    pub code: Option<i32>,
    /// Captured standard error.
    pub stderr: &'a str,
}

impl WrapperChannel {
    /// Classifies one result produced by this wrapper.
    pub fn classify(&self, result: CommandResult<'_>) -> crate::sync::WrapperOutcome {
        let CommandResult { code, stderr } = result;
        // Only the wrapper's own nonce is trusted; the status alone is not
        // enough because a workload can choose any status it likes. An
        // unbounded channel has no markers, and an empty needle must never
        // match every result.
        if !self.failure_marker.is_empty() && stderr.contains(&self.failure_marker) {
            return crate::sync::WrapperOutcome::WrapperFailed;
        }
        if code != Some(WRAPPER_TIMEOUT_EXIT_STATUS) {
            return crate::sync::WrapperOutcome::WorkloadFinished;
        }
        if self.deadline_marker.is_empty() {
            return crate::sync::WrapperOutcome::WorkloadFinished;
        }
        if stderr.contains(&self.deadline_marker) {
            return crate::sync::WrapperOutcome::DeadlineExceeded;
        }
        crate::sync::WrapperOutcome::WorkloadFinished
    }
}

/// The exit status reported when the wrapper itself could not run the workload.
pub(crate) const WRAPPER_FAILURE_EXIT_STATUS: i32 = 252;

/// Wraps a command with no deadline, so every result is a workload result.
pub(crate) fn unbounded_channel(command: &str) -> WrapperChannel {
    WrapperChannel {
        command: command.to_owned(),
        deadline_marker: String::new(),
        failure_marker: String::new(),
    }
}

/// Builds a bounded command together with the markers it prints.
pub(crate) fn wrapper_channel(command: &str, deadline: Instant) -> WrapperChannel {
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let deadline_marker = format!("{DEADLINE_MARKER_PREFIX}{nonce}");
    let failure_marker = format!("{WRAPPER_FAILURE_MARKER_PREFIX}{nonce}");
    let markers = MarkerPair {
        deadline: &deadline_marker,
        failure: &failure_marker,
    };
    let wrapped = bounded_command_inner(command, deadline, &markers);
    WrapperChannel {
        command: wrapped,
        deadline_marker,
        failure_marker,
    }
}

/// The two marker lines one wrapper prints.
#[derive(Clone, Copy)]
struct MarkerPair<'a> {
    /// Marker printed on a deadline stop.
    deadline: &'a str,
    /// Marker printed when the wrapper itself failed.
    failure: &'a str,
}

/// Builds the wrapper text for one deadline and marker pair.
fn bounded_command_inner(command: &str, deadline: Instant, markers: &MarkerPair<'_>) -> String {
    let deadline_marker = markers.deadline;
    let failure_marker = markers.failure;
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .unwrap_or(Duration::ZERO);
    if remaining.is_zero() {
        return format!(
            "printf '%s\n' '{deadline_marker}' >&2; exit {WRAPPER_TIMEOUT_EXIT_STATUS}"
        );
    }
    let timeout = if remaining > Duration::from_secs(5) {
        let term = remaining
            .checked_sub(Duration::from_secs(5))
            .unwrap_or(Duration::ZERO);
        format!(
            "timeout --signal=TERM --kill-after=5s {}.{:03}s",
            term.as_secs(),
            term.subsec_millis()
        )
    } else {
        format!(
            "timeout --signal=KILL {}.{:03}s",
            remaining.as_secs(),
            remaining.subsec_millis()
        )
    };
    // The workload text is passed as a positional argument rather than
    // interpolated into the inner script, so its own quoting survives. The
    // wrapper trusts its own marker file only: a marker line alone would let
    // a workload that prints the same text masquerade as a deadline stop.
    format!(
        concat!(
            "__mriya_marker=$(mktemp) || {{ printf '%s\\n' '{failure}' >&2; exit {failure_status}; }}; ",
            "{timeout} \"${{SHELL:-/bin/sh}}\" -c ",
            "'( eval \"$1\" ); __mriya_status=$?; ",
            "printf %s \"$__mriya_status\" > \"$2\"; ",
            "exit \"$__mriya_status\"' _ {command} \"$__mriya_marker\"; ",
            "__mriya_wrapper=$?; ",
            "if [ -s \"$__mriya_marker\" ]; then ",
            "__mriya_status=$(cat \"$__mriya_marker\"); ",
            "rm -f \"$__mriya_marker\"; exit \"$__mriya_status\"; fi; ",
            "rm -f \"$__mriya_marker\"; ",
            "case \"$__mriya_wrapper\" in ",
            "124|137) printf '%s\\n' '{marker}' >&2; exit {timeout_status};; ",
            "125|126|127) printf '%s\\n' '{failure}' >&2; exit {failure_status};; ",
            "*) exit \"$__mriya_wrapper\";; esac"
        ),
        failure = failure_marker,
        failure_status = WRAPPER_FAILURE_EXIT_STATUS,
        timeout = timeout,
        command = escape(command.into()),
        marker = deadline_marker,
        timeout_status = WRAPPER_TIMEOUT_EXIT_STATUS,
    )
}

/// Builds a shell prefix that exports build cache locations under the
/// volume mount path, but only when the path is a mount point at run time.
///
/// Returns an empty string when cache routing is disabled.
fn cache_routing_preamble(config: &SyncConfig, arm_target: Option<&str>) -> String {
    if !config.route_build_caches {
        return String::new();
    }

    let mount_path = &config.volume_mount_path;
    let escaped_mount = escape(mount_path.as_str().into());

    let exports = [
        ("CARGO_HOME", format!("{mount_path}/cargo")),
        ("RUSTUP_HOME", format!("{mount_path}/rustup")),
        ("CARGO_TARGET_DIR", format!("{mount_path}/target")),
        ("GOMODCACHE", format!("{mount_path}/go/pkg/mod")),
        ("GOCACHE", format!("{mount_path}/go/build-cache")),
        ("PIP_CACHE_DIR", format!("{mount_path}/pip/cache")),
        ("npm_config_cache", format!("{mount_path}/npm/cache")),
        ("YARN_CACHE_FOLDER", format!("{mount_path}/yarn/cache")),
        ("PNPM_STORE_PATH", format!("{mount_path}/pnpm/store")),
    ];

    let mut preamble = String::new();
    preamble.push_str("if mountpoint -q ");
    preamble.push_str(escaped_mount.as_ref());
    preamble.push_str(" 2>/dev/null; then ");
    for (key, value) in exports {
        let export_value = if key == "CARGO_TARGET_DIR" {
            arm_target.map_or(value, str::to_owned)
        } else {
            value
        };
        let escaped_value = escape(export_value.as_str().into());
        preamble.push_str("export ");
        preamble.push_str(key);
        preamble.push('=');
        preamble.push_str(escaped_value.as_ref());
        preamble.push_str("; ");
    }
    preamble.push_str("fi; ");
    preamble
}

/// Builds a shell command that creates all cache subdirectories under the
/// given mount path.
///
/// The command uses `sudo mkdir -p` to create the directory tree idempotently.
/// Sudo is required because the mount point is typically root-owned after
/// mounting, while the SSH user may be non-root (e.g., "ubuntu").
/// Fails silently if the directories cannot be created (the volume may be
/// read-only or the mount may have failed).
///
/// # Example
///
/// ```
/// use mriya::sync::create_cache_directories_command;
///
/// let cmd = create_cache_directories_command("/mriya");
/// assert!(cmd.contains("sudo mkdir -p"));
/// assert!(cmd.contains("/mriya/cargo"));
/// ```
#[must_use]
pub fn create_cache_directories_command(mount_path: &str) -> String {
    let paths: Vec<String> = CACHE_SUBDIRECTORIES
        .iter()
        .map(|sub| {
            let full_path = format!("{mount_path}/{sub}");
            escape(full_path.into()).into_owned()
        })
        .collect();
    format!("sudo mkdir -p {} 2>/dev/null || true", paths.join(" "))
}
