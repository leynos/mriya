//! Remote command wrapping, including optional cache routing.
//!
//! The sync module needs to run remote commands in a predictable working
//! directory and, when a persistent cache volume is mounted, route build caches
//! into that volume. This module centralizes the string-building logic so the
//! top-level sync module remains focused on orchestration.

use camino::Utf8Path;
use shell_escape::unix::escape;

use super::SyncConfig;

/// Marker the verified-cache guard prints before refusing to run a workload.
///
/// The SSH adapter matches this token so a refusal is reported as a setup
/// failure rather than as a workload exit status. It is deliberately distinct
/// from anything a workload would print.
pub(super) const CACHE_GUARD_REFUSED: &str = "MRIYA_CACHE_GUARD=refused";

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

/// How a remote command treats the cache volume mount.
///
/// The two states are the only ones that can reach a remote command: a run
/// without a configured cache, and a run whose configured cache was verified
/// before the command started.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CacheRouting {
    /// No cache volume is configured; keep the guarded historical preamble.
    ///
    /// Exports are applied only when something is mounted at the cache path,
    /// which preserves the behaviour of runs that never configured a volume.
    Unconfigured,
    /// A verified cache volume must still back the mount path.
    ///
    /// The preamble stops before the user command when the path's source is
    /// not the verified device, so a lost or replaced mount cannot silently
    /// redirect build output onto the root filesystem.
    Required {
        /// Guest device path reported when the mount was verified.
        device: String,
    },
}

/// Builds a remote command string with an optional cache routing preamble.
///
/// The remote path is shell-escaped, cache exports are prepended when routing
/// is enabled, and the user command is wrapped with a directory change. For a
/// configured cache the preamble fails closed; for an unconfigured run the
/// historical `mountpoint -q` guard is kept.
pub(crate) fn build_remote_command(
    config: &SyncConfig,
    remote_command: &str,
    routing: &CacheRouting,
) -> String {
    let escaped_path = escape(config.remote_path.as_str().into());
    let cache_preamble = cache_routing_preamble(config, routing);
    if cache_preamble.is_empty() {
        format!("cd {escaped_path} && {remote_command}")
    } else {
        format!("{cache_preamble}cd {escaped_path} && {remote_command}")
    }
}

/// Builds a shell prefix that exports build cache locations under the
/// volume mount path.
///
/// Returns an empty string when cache routing is disabled and no cache is
/// required, so a run that opts out never touches the cache paths. A required
/// cache keeps its source check even when the exports are disabled.
fn cache_routing_preamble(config: &SyncConfig, routing: &CacheRouting) -> String {
    let Some(guard) = mount_guard(config, routing) else {
        return String::new();
    };
    let mut preamble = guard;
    if config.route_build_caches {
        preamble.push_str(&cache_exports(config));
    }
    if matches!(routing, CacheRouting::Unconfigured) {
        preamble.push_str("fi; ");
    }
    preamble
}

/// Returns the guard that opens the preamble, or `None` when none is needed.
fn mount_guard(config: &SyncConfig, routing: &CacheRouting) -> Option<String> {
    let mount_path = &config.volume_mount_path;
    let escaped_mount = escape(mount_path.as_str().into());
    match routing {
        // A run without a configured cache has nothing to guard when routing
        // is disabled, but a required cache must still be verified.
        CacheRouting::Unconfigured if !config.route_build_caches => None,
        CacheRouting::Unconfigured => Some(format!(
            "if mountpoint -q {escaped_mount} 2>/dev/null; then "
        )),
        CacheRouting::Required { device } => {
            let escaped_device = escape(device.as_str().into());
            let message = escape(
                format!(
                    "{CACHE_GUARD_REFUSED}: cache volume is not mounted at {mount_path} from {device}; refusing to run"
                )
                .into(),
            );
            Some(format!(
                concat!(
                    "if [ \"$(findmnt -no SOURCE --mountpoint {mount} 2>/dev/null)\" != {device} ]; then ",
                    "printf '%s\\n' {message} >&2; exit 1; fi; "
                ),
                mount = escaped_mount,
                device = escaped_device,
                message = message,
            ))
        }
    }
}

/// Returns the export statements for every cache variable.
fn cache_exports(config: &SyncConfig) -> String {
    let mount_path = &config.volume_mount_path;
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
    for (key, value) in exports {
        let escaped_value = escape(value.into());
        preamble.push_str("export ");
        preamble.push_str(key);
        preamble.push('=');
        preamble.push_str(escaped_value.as_ref());
        preamble.push_str("; ");
    }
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
#[cfg(test)]
#[must_use]
pub(crate) fn mount_cache_command(config: &SyncConfig) -> String {
    let path = escape(config.volume_mount_path.as_str().into());
    let create_dirs = if config.create_cache_directories {
        format!(
            "if [ \"$status\" -eq 0 ]; then {create_dirs}; fi; ",
            create_dirs =
                create_cache_directories_command(&config.volume_mount_path, &config.ssh_user)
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
/// given mount path and gives them to `owner`.
///
/// The command uses `sudo mkdir -p` to create the directory tree idempotently,
/// then `sudo chown` because a directory created by root is not writable by a
/// non-root SSH user. Sudo is required for the same reason. The command does
/// not mask failures: a read-only or full filesystem must fail the cache step
/// rather than let a toolchain write somewhere else.
///
/// # Parameters
///
/// - `mount_path`: guest directory the cache volume is mounted at.
/// - `owner`: guest user that receives the created directories.
///
/// # Returns
///
/// Shell text that creates the directories and gives them to `owner`. The
/// caller must execute it and check its status.
///
/// # Examples
///
/// ```
/// use mriya::sync::create_cache_directories_command;
///
/// let cmd = create_cache_directories_command("/mriya", "ubuntu");
/// assert!(cmd.contains("sudo mkdir -p"));
/// assert!(cmd.contains("sudo chown ubuntu"));
/// assert!(cmd.contains("/mriya/cargo"));
/// ```
#[must_use]
pub fn create_cache_directories_command(mount_path: &str, owner: &str) -> String {
    let paths: Vec<String> = CACHE_SUBDIRECTORIES
        .iter()
        .map(|sub| {
            let full_path = format!("{mount_path}/{sub}");
            escape(full_path.into()).into_owned()
        })
        .collect();
    let escaped_owner = escape(owner.into());
    let joined = paths.join(" ");
    format!("sudo mkdir -p {joined} && sudo chown {escaped_owner} {joined}")
}

/// Builds the rsync exclusion for a cache mounted below the remote destination.
///
/// Both guest paths are normalized before they are compared, so equivalent
/// spellings such as `/work`, `/work/` and `/work/.` all protect a cache at
/// `/work/cache`; without that, a destination written as `/work/.` would leave
/// the mounted cache exposed to `--delete`. Returns `None` when the mount is
/// not below `remote_path` or is the destination itself. Rsync reads the
/// result as a filter pattern, so the literal wildcard characters are escaped;
/// otherwise a mount such as `cache[1]` would protect a different name and
/// leave the real cache exposed to `--delete`.
pub(super) fn cache_exclusion(volume_mount_path: &str, remote_path: &Utf8Path) -> Option<String> {
    let remote = normalize_guest_path(remote_path.as_str());
    let mount = normalize_guest_path(volume_mount_path);
    // A relative destination that normalizes to nothing (`.` or `./`) gives no
    // lexical path an absolute mount can sit below, and building `/` from it
    // would wrongly match one.
    if remote.is_empty() {
        return None;
    }
    let workspace = format!("{}/", remote.trim_end_matches('/'));
    let relative = mount
        .strip_prefix(&workspace)
        .filter(|relative| !relative.is_empty())?
        .trim_end_matches('/');
    // Rsync only treats a backslash as an escape while wildcard matching is
    // active. Without a wildcard, escaping it would make the pattern match two
    // backslashes; with one, it must be escaped or a literal backslash before
    // a letter would be read as an escape.
    let has_wildcard = relative.contains(['*', '?', '[']);
    let escaped = if has_wildcard {
        relative
            .replace('\\', "\\\\")
            .replace('*', "\\*")
            .replace('?', "\\?")
            .replace('[', "\\[")
    } else {
        relative.to_owned()
    };
    Some(format!("/{escaped}"))
}

/// Reports whether the workspace destination is the cache mount or inside it.
///
/// Both paths are normalized lexically, so equivalent spellings such as
/// `/work/cache/.` and `/work/cache/` compare equal to `/work/cache`. A
/// destination at or below the mount is the mounted volume itself (or a
/// directory on it), so an rsync `--delete` would remove cache entries that
/// are absent from the local source; the caller refuses it before building
/// the transfer.
pub(super) fn destination_within_cache(volume_mount_path: &str, remote_path: &Utf8Path) -> bool {
    let mount = normalize_guest_path(volume_mount_path);
    if mount.is_empty() {
        return false;
    }
    let remote = normalize_guest_path(remote_path.as_str());
    if remote == mount {
        return true;
    }
    // Trim the separator so a mount at the root still produces a prefix
    // (`/`) that every absolute destination starts with.
    remote
        .strip_prefix(mount.trim_end_matches('/'))
        .is_some_and(|remainder| remainder.starts_with('/'))
}

/// Resolves the `.` and `..` components of a guest path lexically.
///
/// Rsync compares the destination it is given with the mount path in the
/// configuration, and equivalent spellings such as `/work/.` must be treated
/// the same. The paths are guest paths, so this is deliberately a lexical
/// normalization: no filesystem lookup is performed, and a leading `/` is
/// preserved. Repeated separators collapse, `.` components are dropped, and
/// `..` removes the preceding ordinary component; a `..` above the root is
/// clamped at the root, matching how the guest kernel resolves it.
fn normalize_guest_path(path: &str) -> String {
    let is_absolute = path.starts_with('/');
    let mut components: Vec<&str> = Vec::new();
    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                components.pop();
            }
            other => components.push(other),
        }
    }
    let joined = components.join("/");
    if is_absolute {
        format!("/{joined}")
    } else {
        joined
    }
}
