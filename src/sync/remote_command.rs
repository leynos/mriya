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
/// shell leaves no marker; that case is reported as this status plus
/// [`DEADLINE_MARKER`] on standard error, so a caller that sees the status
/// without the marker still records a workload failure.
pub(crate) const WRAPPER_TIMEOUT_EXIT_STATUS: i32 = 251;

/// The standard-error line the bounded wrapper prints on a deadline stop.
///
/// The status alone would collide with a workload that chooses the same
/// number, so the marker is what makes the wrapper's own stop distinguishable.
pub(crate) const DEADLINE_MARKER: &str = "mriya: command lifetime exceeded";

/// Reports whether a command result is a deadline stop reported by the wrapper.
pub(crate) fn is_wrapper_timeout(code: Option<i32>, stderr: &str) -> bool {
    code == Some(WRAPPER_TIMEOUT_EXIT_STATUS) && stderr.contains(DEADLINE_MARKER)
}

/// The exit status reported when the wrapper cannot create its marker file.
const WRAPPER_SETUP_FAILURE_EXIT_STATUS: i32 = 252;

/// Wraps `command` so the guest stops it once `deadline` passes.
///
/// The remaining lifetime is read when the command is built, so successive
/// invocations share one absolute budget rather than each receiving a fresh
/// one. The wrapper runs the workload in a subshell that records its status in
/// a marker file. When `timeout` kills that subshell first, no marker exists
/// and the wrapper reports [`WRAPPER_TIMEOUT_EXIT_STATUS`]; otherwise the
/// workload's own status is reported unchanged. That is what keeps a deadline
/// stop distinguishable from a workload that happens to exit 124.
///
/// A deadline that has already passed yields the sentinel status rather than a
/// `timeout 0`, because `timeout 0` means "no limit".
pub(crate) fn bounded_command(command: &str, deadline: Instant) -> String {
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .unwrap_or(Duration::ZERO);
    if remaining.is_zero() {
        return format!(
            "printf '%s\n' '{DEADLINE_MARKER}' >&2; exit {WRAPPER_TIMEOUT_EXIT_STATUS}"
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
    // interpolated into the inner script, so its own quoting survives.
    format!(
        concat!(
            "__mriya_marker=$(mktemp) || exit {setup}; ",
            "{timeout} \"${{SHELL:-/bin/sh}}\" -c ",
            "'( eval \"$1\" ); __mriya_status=$?; ",
            "printf %s \"$__mriya_status\" > \"$2\"; ",
            "exit \"$__mriya_status\"' _ {command} \"$__mriya_marker\"; ",
            "__mriya_wrapper=$?; ",
            "if [ -s \"$__mriya_marker\" ]; then ",
            "__mriya_status=$(cat \"$__mriya_marker\"); ",
            "rm -f \"$__mriya_marker\"; exit \"$__mriya_status\"; fi; ",
            "rm -f \"$__mriya_marker\"; ",
            "printf '%s\\n' '{marker}' >&2; exit {timeout_status}"
        ),
        setup = WRAPPER_SETUP_FAILURE_EXIT_STATUS,
        timeout = timeout,
        command = escape(command.into()),
        marker = DEADLINE_MARKER,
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
