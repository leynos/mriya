//! Remote command wrapping, including optional cache routing.
//!
//! The sync module needs to run remote commands in a predictable working
//! directory and, when a persistent cache volume is mounted, route build caches
//! into that volume. This module centralizes the string-building logic so the
//! top-level sync module remains focused on orchestration.

use std::fmt::Write as _;

use shell_escape::unix::escape;
use thiserror::Error;

use super::{RemoteCommandOutput, SyncConfig};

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

/// Why releasing the cache volume before cleanup failed.
#[derive(Debug, Error)]
pub(crate) enum CacheReleaseError {
    /// The remote release command ran but did not exit successfully.
    #[error("{detail}")]
    CommandFailed {
        /// Human-readable status description including stderr when present.
        detail: String,
    },
    /// The SSH call itself could not run or was stopped at its deadline.
    #[error("{message}")]
    Transport {
        /// Transport failure rendered by the command runner.
        message: String,
    },
}

/// Builds the shell command that flushes and unmounts the cache volume.
///
/// The mount path is shell-escaped because it is interpolated into the remote
/// command sent over SSH. The command flushes dirty data before unmounting so
/// a successfully released volume is consistent for cleanup to detach.
///
/// For example, `/mriya` yields
/// `sync; if mountpoint -q /mriya; then sudo umount /mriya; fi`, while a path
/// containing spaces is quoted as a single shell word.
#[must_use]
pub(crate) fn release_cache_command(mount_path: &str) -> String {
    let escaped = escape(mount_path.into());
    format!("sync; if mountpoint -q {escaped}; then sudo umount {escaped}; fi")
}

/// Describes a non-success remote status, including trimmed stderr when there
/// is any.
pub(crate) fn remote_status_detail(output: &RemoteCommandOutput) -> String {
    let stderr = output.stderr.trim();
    match (output.exit_code, stderr.is_empty()) {
        (Some(code), true) => format!("remote command exited with status {code}"),
        (Some(code), false) => format!("remote command exited with status {code}: {stderr}"),
        (None, true) => String::from("remote command terminated without an exit status"),
        (None, false) => {
            format!("remote command terminated without an exit status: {stderr}")
        }
    }
}

/// Builds a remote command string with an optional cache routing preamble.
///
/// The remote path is shell-escaped, cache exports are prepended when enabled,
/// and the user command is wrapped with a directory change.
pub(crate) fn build_remote_command(config: &SyncConfig, remote_command: &str) -> String {
    let escaped_path = escape(config.remote_path.as_str().into());
    let cache_preamble = cache_routing_preamble(config);
    if cache_preamble.is_empty() {
        format!("cd {escaped_path} && {remote_command}")
    } else {
        format!("{cache_preamble}cd {escaped_path} && {remote_command}")
    }
}

/// Builds a shell prefix that exports build cache locations under the
/// volume mount path, only when the path is a mount point at run time.
///
/// Returns an empty string when cache routing is disabled.
fn cache_routing_preamble(config: &SyncConfig) -> String {
    if !config.route_build_caches {
        return String::new();
    }
    let mount_path = config.volume_mount_path.as_str();
    let escaped_mount = escape(mount_path.into());
    let mut preamble = format!(
        "if mountpoint -q {} 2>/dev/null; then ",
        escaped_mount.as_ref()
    );
    for (key, subdir) in CACHE_EXPORTS {
        let value = format!("{mount_path}/{subdir}");
        let escaped_value = escape(value.into());
        let _written = write!(preamble, "export {key}={}; ", escaped_value.as_ref());
    }
    preamble.push_str("fi; ");
    preamble
}

/// Cache environment variables and their subdirectories under the mount path.
const CACHE_EXPORTS: &[(&str, &str)] = &[
    ("CARGO_HOME", "cargo"),
    ("RUSTUP_HOME", "rustup"),
    ("CARGO_TARGET_DIR", "target"),
    ("GOMODCACHE", "go/pkg/mod"),
    ("GOCACHE", "go/build-cache"),
    ("PIP_CACHE_DIR", "pip/cache"),
    ("npm_config_cache", "npm/cache"),
    ("YARN_CACHE_FOLDER", "yarn/cache"),
    ("PNPM_STORE_PATH", "pnpm/store"),
];

/// Builds the shell command that mounts the cache volume and reports its result.
///
/// The command reports the volume's final state, not the mount command's own
/// status: it exits 0 only when the path is a mount point afterwards, whether
/// it already was or a mount made it one. Otherwise it creates the mount point
/// and mounts `/dev/vdb`, then checks the path again. A mount that reports
/// success but leaves the path unmounted is therefore a failure, not a success.
///
/// A failure with status 255 is reported as 1. The SSH client reserves 255 for
/// its own failures, so a remote 255 would be indistinguishable from a broken
/// connection and would hide whether the mount ran at all. Every other failure
/// status is returned unchanged, and a mount that failed while another mount
/// made the path usable is reported as success. Mount stderr is not suppressed,
/// so the process runner forwards it and the captured result carries it.
///
/// When `create_cache_directories` is enabled, the subdirectories are created
/// on either successful path, including an already-mounted volume. Creation is
/// best-effort and never changes the reported status.
#[must_use]
pub(crate) fn mount_cache_command(config: &SyncConfig) -> String {
    let path = escape(config.volume_mount_path.as_str().into());
    let create_dirs = if config.create_cache_directories {
        format!(
            "if [ \"$status\" -eq 0 ]; then {create_dirs}; fi; ",
            create_dirs = create_cache_directories_command(&config.volume_mount_path)
        )
    } else {
        String::new()
    };

    format!(
        concat!(
            "if mountpoint -q {path} 2>/dev/null; then status=0; else ",
            "sudo mkdir -p {path} && sudo mount /dev/vdb {path}; status=$?; ",
            "if mountpoint -q {path} 2>/dev/null; then status=0; ",
            "elif [ \"$status\" -eq 0 ]; then status=1; fi; fi; ",
            "if [ \"$status\" -eq 255 ]; then exit 1; fi; ",
            "{create_dirs}",
            "exit \"$status\""
        ),
        path = path,
        create_dirs = create_dirs
    )
}

/// Prefix that identifies a completion record on the workload's stderr.
pub const COMPLETION_RECORD_PREFIX: &str = "__MRIYA_COMPLETION__:";

/// Builds the wrapped workload payload that emits a completion record.
///
/// Only the workload is wrapped in a child shell. The wrapper runs the
/// workload, captures its exit status, and writes exactly one control record
/// carrying the per-invocation nonce and status to stderr after the workload
/// exits. The workload's own stdout and stderr are inherited unchanged.
///
/// The record is preceded by one newline so it always starts on its own line,
/// even when the workload's stderr did not end with one. Verification removes
/// that synthetic newline together with the record, preserving the workload's
/// exact stderr text.
///
/// The nonce is embedded in the wrapper as a shell-escaped literal, so a value
/// containing quotes or spaces cannot alter the shell text. The wrapper's
/// final status is always zero: the workload's status is carried in the record,
/// while a non-zero wrapper status would mean the record could not be
/// delivered.
///
/// Runs the workload through a POSIX `sh -c` child shell.
///
/// The child shell is `/bin/sh` (`dash` on Ubuntu 24.04), not the login shell,
/// so Bash-only syntax is unsupported unless the workload invokes Bash itself.
/// The wrapper emits one completion record after the workload exits, keeping a
/// workload exit status of 255 distinct from SSH's own status 255.
pub(crate) fn build_completion_wrapper(remote_command: &str, nonce: &str) -> String {
    let escaped_command = escape(remote_command.into());
    let escaped_nonce = escape(nonce.into());
    format!(
        concat!(
            "sh -c {escaped_command}; mriya_status=$?; ",
            "printf '\\n{prefix}%s:%s\\n' {escaped_nonce} \"$mriya_status\" >&2; ",
            "exit 0"
        ),
        escaped_command = escaped_command,
        prefix = COMPLETION_RECORD_PREFIX,
        escaped_nonce = escaped_nonce
    )
}

/// Produces one completion record line for `nonce` and `status`.
///
/// The returned line includes the leading separator newline the wrapper emits,
/// so it can be appended directly to a workload's stderr. Test doubles use it
/// to emulate the remote wrapper; production verification accepts the same
/// shape from the shell wrapper.
///
/// # Parameters
///
/// - `nonce`: per-invocation nonce the record must carry.
/// - `status`: workload exit status to report.
///
/// # Returns
///
/// The complete record, including both the leading separator newline and the
/// trailing newline.
#[must_use]
pub fn completion_record_line(nonce: &str, status: i32) -> String {
    format!("\n{COMPLETION_RECORD_PREFIX}{nonce}:{status}\n")
}

/// Extracts the nonce a completion wrapper expects in its record.
///
/// Test doubles use this to answer a wrapped workload the way the remote
/// wrapper would. The parser understands the shell quoting produced by
/// [`build_completion_wrapper`], so it recovers the exact nonce rather than a
/// best-effort prefix.
pub(crate) fn extract_completion_nonce(command: &str) -> Option<String> {
    let marker = format!("printf '\\n{COMPLETION_RECORD_PREFIX}%s:%s\\n' ");
    let rest = command.split_once(&marker)?.1;
    parse_shell_word(rest)
}

/// Parses one shell-escaped word from the start of `text`.
fn parse_shell_word(text: &str) -> Option<String> {
    let mut parsed = String::new();
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            ' ' | '\t' | '\n' => break,
            '\'' => {
                let quoted: String = chars.by_ref().take_while(|inner| *inner != '\'').collect();
                parsed.push_str(&quoted);
            }
            '\\' => parsed.push(chars.next()?),
            other => parsed.push(other),
        }
    }
    (!parsed.is_empty()).then_some(parsed)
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
