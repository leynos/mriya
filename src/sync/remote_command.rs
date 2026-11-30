//! Remote command wrapping, including optional cache routing.
//!
//! The sync module needs to run remote commands in a predictable working
//! directory and, when a persistent cache volume is mounted, route build caches
//! into that volume. This module centralizes the string-building logic so the
//! top-level sync module remains focused on orchestration.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
    let cache_preamble = cache_routing_preamble(config);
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
    let cache_preamble = cache_routing_preamble(config);
    let arm_target = if config.route_build_caches {
        let mount = escape(config.volume_mount_path.as_str().into());
        let target = escape(command.target_dir.as_str().into());
        format!("if mountpoint -q {mount} 2>/dev/null; then export CARGO_TARGET_DIR={target}; fi; ")
    } else {
        String::new()
    };
    let environment_preamble = command
        .environment
        .map_or_else(String::new, SourceEnvironment::exports);
    format!(
        "{environment_preamble}{cache_preamble}{arm_target}cd {escaped_dir} && {remote}",
        remote = command.remote_command
    )
}

/// Wraps `command` so the guest stops it once `deadline` passes.
///
/// The remaining lifetime is read when the command is built, so successive
/// invocations share one absolute budget rather than each receiving a fresh
/// one. At least one second is always granted, because `timeout 0` would mean
/// "no limit".
pub(crate) fn bounded_command(command: &str, deadline: Instant) -> String {
    let now_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .unwrap_or(Duration::ZERO)
        .as_secs();
    let deadline_epoch = now_epoch.saturating_add(remaining);
    format!(
        concat!(
            "now=$(date +%s); remaining=$(({deadline_epoch} - now)); ",
            "if [ \"$remaining\" -lt 1 ]; then exit 124; fi; ",
            "timeout --signal=TERM --kill-after=5s \"$remaining\"s ",
            "\"${{SHELL:-/bin/sh}}\" -c {command}"
        ),
        deadline_epoch = deadline_epoch,
        command = escape(command.into())
    )
}

/// Builds a shell prefix that exports build cache locations under the
/// volume mount path, but only when the path is a mount point at run time.
///
/// Returns an empty string when cache routing is disabled.
fn cache_routing_preamble(config: &SyncConfig) -> String {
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
        let escaped_value = escape(value.into());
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
