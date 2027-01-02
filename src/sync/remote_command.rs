//! Remote command wrapping, including optional cache routing.
//!
//! The sync module needs to run remote commands in a predictable working
//! directory and, when a persistent cache volume is mounted, route build caches
//! into that volume. Collection also needs a workspace-root guard that rejects
//! a replaced or symlinked workspace before commands and reverse transfers
//! run. This module centralizes the string-building logic so the top-level sync
//! module remains focused on orchestration.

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

/// The workspace root and optional captured identity for guarded commands.
///
/// Collection commands and reverse transfers anchor at the same root and
/// verify the same identity, so grouping the two values keeps the builders
/// from taking a growing list of string arguments.
pub(crate) struct RootGuard<'a> {
    /// Workspace root path the guard opens and anchors to.
    root: &'a str,
    /// Root identity captured by an earlier boundary check, when known.
    identity: Option<&'a str>,
}

impl<'a> RootGuard<'a> {
    /// Builds a guard for `root`, verifying `expected_identity` when present.
    pub(crate) const fn new(root: &'a str, expected_identity: Option<&'a str>) -> Self {
        Self {
            root,
            identity: expected_identity,
        }
    }

    /// Returns the shell-escaped root assignment prefix.
    fn root_assignment(&self) -> String {
        let escaped_root = escape(self.root.into());
        format!("root={escaped_root}; ")
    }

    /// Returns the identity check for the captured root identity, when known.
    fn identity_check(&self) -> String {
        self.identity.map_or_else(String::new, |identity| {
            let escaped = escape(identity.into());
            format!(
                concat!(
                    "expected_root_identity={escaped}; ",
                    "actual_root_identity=$(stat -L -c '%d:%i' /proc/self/fd/9) || exit 1; ",
                    "if [ \"$actual_root_identity\" != \"$expected_root_identity\" ]; then ",
                    "printf 'mriya: workspace root changed: %s\\n' \"$root\" >&2; exit 42; fi; "
                ),
                escaped = escaped
            )
        })
    }
}

/// A declared relative path selected by a collection transfer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DeclaredPath<'a>(&'a str);

impl<'a> DeclaredPath<'a> {
    /// Wraps the declared path text.
    pub(crate) const fn new(path: &'a str) -> Self { Self(path) }

    /// Returns the declared path text.
    const fn as_str(self) -> &'a str { self.0 }
}

/// The declared path's split into normalized form and escaped shell operand.
fn normalize_declared_path<'a>(path: &DeclaredPath<'a>) -> (&'a str, String) {
    let trimmed = path.as_str().trim_end_matches('/');
    let normalized = trimmed.strip_prefix("./").unwrap_or(trimmed);
    let escaped = escape(normalized.into()).into_owned();
    (normalized, escaped)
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

/// Shell checks that reject a symlinked or replaced workspace root and anchor
/// the shell to the opened directory through `/proc/self/fd/9`.
///
/// The initial `test -L` rejects an existing symlink root. The directory is
/// then opened as descriptor 9, after which the path is checked again and
/// compared with the descriptor with `test -ef`. That second check catches a
/// replacement between the first test and the open, and `cd` through the
/// descriptor keeps later commands on the opened inode if the path is replaced
/// afterwards. Exit status 42 is the collection boundary sentinel; other
/// failures return status 1 so callers treat them as transient command
/// failures instead of a symbolic-link rejection.
const WORKSPACE_ROOT_CHECKS: &str = concat!(
    "if [ -L \"$root\" ]; then ",
    "printf 'mriya: symbolic link component: %s\\n' \"$root\" >&2; exit 42; fi; ",
    "if ! [ -d \"$root\" ]; then ",
    "printf 'mriya: workspace root is not a directory: %s\\n' \"$root\" >&2; exit 1; fi; ",
    "exec 9< \"$root\" || exit 1; ",
    "if [ -L \"$root\" ] || ! [ \"$root\" -ef /proc/self/fd/9 ]; then ",
    "printf 'mriya: symbolic link component: %s\\n' \"$root\" >&2; exit 42; fi; ",
    "cd /proc/self/fd/9 || exit 1; "
);

/// Builds the `--rsync-path` wrapper that anchors the remote sender at `root`.
///
/// rsync appends its server arguments after the wrapper, so the wrapper reads
/// the root from its first argument, applies the same descriptor-anchored
/// guard as collection commands, optionally verifies the captured root
/// identity, rejects a missing declared path with rsync's link-stat failure,
/// and then executes the remote `rsync` with the remaining arguments. The
/// wrapper is passed as one shell command string; the script, root, identity
/// and declared path are shell-escaped, so a workspace path containing spaces
/// or metacharacters is one literal operand.
pub(crate) fn workspace_rsync_path(
    guard: &RootGuard<'_>,
    declared_path: Option<DeclaredPath<'_>>,
) -> String {
    let identity_check = guard.identity_check();
    let declared_check = declared_path.map_or_else(String::new, declared_path_check);
    let script = format!(
        "root=$1; shift; {WORKSPACE_ROOT_CHECKS}{identity_check}{declared_check}exec rsync \"$@\""
    );
    let escaped_script = escape(script.into());
    let escaped_root = escape(guard.root.into());
    format!("sh -c {escaped_script} mriya {escaped_root}")
}

/// Builds the shell check for a declared path inside the guarded root.
///
/// Every cumulative prefix is tested for a symbolic link before the declared
/// leaf is checked for absence, so a raced intermediate link is reported as a
/// boundary rejection rather than a missing path. A genuinely missing path
/// reports rsync's own `link_stat` failure text and status 23, preserving the
/// transfer error callers already surface. The path is shell-escaped because
/// it comes from the collection request.
fn declared_path_check(path: DeclaredPath<'_>) -> String {
    let (normalized, escaped) = normalize_declared_path(&path);
    let mut check = String::new();
    let mut prefix = String::new();
    for component in normalized.split('/').filter(|part| !part.is_empty()) {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(component);
        let operand = escape(format!("./{prefix}").into());
        let segment = format!(
            concat!(
                "prefix={operand}; ",
                "if [ -L \"$prefix\" ]; then ",
                "printf 'mriya: symbolic link component: %s\\n' \"$prefix\" >&2; ",
                "exit 42; fi; "
            ),
            operand = operand
        );
        check.push_str(&segment);
    }
    let segment = format!(
        concat!(
            "declared_path={escaped}; ",
            "if [ ! -e \"./$declared_path\" ] && [ ! -L \"./$declared_path\" ]; then ",
            "printf 'rsync: link_stat \"%s\" failed: No such file or directory (2)\\n' ",
            "\"$declared_path\" >&2; exit 23; fi; "
        ),
        escaped = escaped
    );
    check.push_str(&segment);
    check
}

/// Builds a collection workspace command that runs at a guarded workspace root
/// and verifies the supplied root identity when one was captured earlier.
pub(crate) fn build_guarded_remote_command_with_identity(
    config: &SyncConfig,
    guard: &RootGuard<'_>,
    remote_command: &str,
) -> String {
    let cache_preamble = cache_routing_preamble(config);
    let root_assignment = guard.root_assignment();
    let identity_check = guard.identity_check();
    format!(
        "{cache_preamble}{root_assignment}{WORKSPACE_ROOT_CHECKS}{identity_check}cd . || exit 1; {remote_command}"
    )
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
