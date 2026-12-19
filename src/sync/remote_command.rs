//! Remote command wrapping, including optional cache routing.
//!
//! The sync module needs to run remote commands in a predictable working
//! directory and, when a persistent cache volume is mounted, route build caches
//! into that volume. This module centralizes the string-building logic so the
//! top-level sync module remains focused on orchestration.

use camino::Utf8Path;
use shell_escape::unix::escape;

use super::{
    SyncConfig,
    guest::{GuardToken, GuestOwner, MountPath},
};

/// Exit status the verified-cache guard uses when it refuses to start.
///
/// The value is reserved for the guard so a workload's own non-zero status,
/// even when its output contains text copied from the command line, is not
/// mistaken for a guard refusal.
pub(super) const CACHE_GUARD_REFUSAL_STATUS: i32 = 125;

/// Format string the guard uses to print protocol markers on fresh lines.
///
/// The leading newline keeps a marker on its own line even when an SSH
/// startup file such as `~/.ssh/rc` writes to standard error without a
/// trailing newline. The sent command carries the literal two-character
/// `\n` escape, so OpenSSH diagnostics that quote the command cannot match
/// the marker as a complete protocol line.
pub(super) const GUARD_MARKER_PRINTF: &str = "printf '\\n%s\\n' ";

/// Builds the per-invocation token the verified-cache guard prints when it
/// refuses to run a workload.
///
/// The token is random so a workload cannot guess it: matching a static marker
/// would misreport a workload that printed that text and exited non-zero as a
/// cache setup failure.
#[must_use]
pub(super) fn generate_guard_token() -> GuardToken { GuardToken::generate() }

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
    guard_token: &GuardToken,
) -> String {
    let escaped_path = escape(config.remote_path.as_str().into());
    let cache_preamble = cache_routing_preamble(config, routing, guard_token);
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
fn cache_routing_preamble(
    config: &SyncConfig,
    routing: &CacheRouting,
    guard_token: &GuardToken,
) -> String {
    let Some(guard) = mount_guard(config, routing, guard_token) else {
        return String::new();
    };
    let mut preamble = guard;
    if config.route_build_caches {
        preamble.push_str(&cache_exports(config));
    }
    if matches!(routing, CacheRouting::Required { .. }) {
        let marker = escape(guard_token.started_marker().into());
        preamble.push_str(GUARD_MARKER_PRINTF);
        preamble.push_str(&marker);
        preamble.push_str(" >&2; ");
    }
    if matches!(routing, CacheRouting::Unconfigured) {
        preamble.push_str("fi; ");
    }
    preamble
}

/// Returns the guard that opens the preamble, or `None` when none is needed.
fn mount_guard(
    config: &SyncConfig,
    routing: &CacheRouting,
    guard_token: &GuardToken,
) -> Option<String> {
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
            // The marker starts on a fresh line so the classifier can require
            // a complete protocol record even after unterminated SSH startup
            // stderr. SSH diagnostics may include the sent command (and thus
            // both marker literals) on a prefixed line; only the guard's own
            // output is an exact marker line.
            let marker = escape(guard_token.refusal_marker().into());
            let diagnostic = escape(
                format!(
                    "mriya: cache volume is not mounted at {mount_path} from {device}; refusing to run"
                )
                .into(),
            );
            Some(format!(
                concat!(
                    "if [ \"$(findmnt -no SOURCE --mountpoint {mount} 2>/dev/null)\" != {device} ]; then ",
                    "{marker_printf}{marker} >&2; printf '%s\\n' {diagnostic} >&2; exit {status}; fi; "
                ),
                mount = escaped_mount,
                device = escaped_device,
                marker_printf = GUARD_MARKER_PRINTF,
                marker = marker,
                diagnostic = diagnostic,
                status = CACHE_GUARD_REFUSAL_STATUS,
            ))
        }
    }
}

/// Returns the export statements for every cache variable.
pub(super) fn cache_exports(config: &SyncConfig) -> String {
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
    create_cache_directories(&MountPath::from(mount_path), &GuestOwner::from(owner))
}

/// Builds the cache-directory command from typed guest values.
///
/// Each managed path is checked for a symlink first, component by component
/// below the mount path: `[ -L ]` inspects only the final component, so a
/// symlink left in the cache by an earlier run at `<mount>/go` could otherwise
/// pass the check for `<mount>/go/pkg/mod` while `sudo mkdir -p` and
/// `sudo chown` follow it and change the owner of a directory outside the
/// volume. The whole command is refused rather than skipping the link, so an
/// unexpected guest state is reported instead of silently partly prepared.
fn create_cache_directories(mount_path: &MountPath, owner: &GuestOwner) -> String {
    let path_str = mount_path.as_str();
    let raw_paths: Vec<String> = CACHE_SUBDIRECTORIES
        .iter()
        .map(|sub| format!("{path_str}/{sub}"))
        .collect();
    let checked_paths = checked_cache_paths(path_str);
    // Each check names the offending path twice so both the diagnostic and the
    // refusal identify the same entry. The pieces are concatenated by hand
    // because the lint baseline rejects both `format!`-per-item collection and
    // appending a `format!` to a `String`.
    let mut checks = String::new();
    for full_path in &checked_paths {
        let escaped = escape(full_path.as_str().into());
        checks.push_str("if [ -L ");
        checks.push_str(&escaped);
        checks.push_str(
            " ]; then printf 'mriya: cache path %s is a symlink; refusing to change its owner\\n' ",
        );
        checks.push_str(&escaped);
        checks.push_str(" >&2; exit 1; fi; ");
    }
    let paths: Vec<String> = raw_paths
        .iter()
        .map(|full_path| escape(full_path.as_str().into()).into_owned())
        .collect();
    let escaped_owner = escape(owner.as_str().into());
    let joined = paths.join(" ");
    format!("{checks}sudo mkdir -p {joined} && sudo chown {escaped_owner} {joined}")
}

/// Returns every directory under `mount_path` that must not be a symlink.
///
/// Each managed subdirectory contributes all of its components below the
/// mount, so a symlink at an intermediate component such as `<mount>/go` is
/// refused before `mkdir -p` or `chown` can follow it.
fn checked_cache_paths(mount_path: &str) -> Vec<String> {
    let mut checked: Vec<String> = Vec::new();
    for subdir in CACHE_SUBDIRECTORIES {
        let mut current = mount_path.to_owned();
        for component in subdir.split('/') {
            current.push('/');
            current.push_str(component);
            if !checked.contains(&current) {
                checked.push(current.clone());
            }
        }
    }
    checked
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
pub(super) fn cache_exclusion(
    volume_mount_path: &MountPath,
    remote_path: &Utf8Path,
) -> Option<String> {
    let remote = normalize_guest_path(remote_path.as_str());
    let mount = normalize_guest_path(volume_mount_path.as_str());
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
pub(super) fn destination_within_cache(
    volume_mount_path: &MountPath,
    remote_path: &Utf8Path,
) -> bool {
    let mount = normalize_guest_path(volume_mount_path.as_str());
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
pub(crate) fn normalize_guest_path(path: &str) -> String {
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
