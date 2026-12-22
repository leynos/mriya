//! Builds remote command strings and the cache-routing preamble.

use camino::Utf8Path;
use shell_escape::unix::escape;

use crate::{provenance::SourceEnvironment, sync::SyncConfig};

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
    let escaped_path = escape(cd_operand(config.remote_path.as_str()).into());
    let environment_preamble = environment.map_or_else(String::new, source_exports);
    let cache_preamble = cache_routing_preamble(config, None);
    format!("{environment_preamble}{cache_preamble}cd {escaped_path} && {remote_command}")
}

/// Returns a `cd` operand that cannot be resolved through `CDPATH`.
///
/// POSIX `cd` searches `CDPATH` for a relative operand, so `cd work/a` can
/// land outside the SSH user's home even though rsync placed the tree there.
/// A leading `./` keeps the lookup relative to the shell's working directory;
/// absolute paths are already unambiguous.
fn cd_operand(path: &str) -> String {
    if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("./{path}")
    }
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
    let escaped_dir = escape(cd_operand(command.arm_dir.as_str()).into());
    let cache_preamble = cache_routing_preamble(config, Some(command.target_dir.as_str()));
    let environment_preamble = command.environment.map_or_else(String::new, source_exports);
    format!(
        "{environment_preamble}{cache_preamble}cd {escaped_dir} && {remote}",
        remote = command.remote_command
    )
}

/// Renders the three `MRIYA_SOURCE_*` exports for a remote shell command.
///
/// Every value is shell-escaped. All three variables are always exported, so
/// a build script can test for emptiness rather than for a missing variable.
/// The domain type carries the facts; the shell syntax belongs here in the
/// sync adapter.
pub(crate) fn source_exports(environment: &SourceEnvironment) -> String {
    let commit = environment.commit.as_deref().unwrap_or_default();
    let dirty = match environment.dirty {
        Some(true) => "true",
        Some(false) => "false",
        None => "unknown",
    };
    format!(
        "export MRIYA_SOURCE_COMMIT={commit}; export MRIYA_SOURCE_DIRTY={dirty}; \
         export MRIYA_SOURCE_DIGEST={digest}; ",
        commit = escape(commit.into()),
        digest = escape(environment.tree_digest.as_str().into()),
    )
}

/// Builds the command that creates the per-arm Cargo target directories.
///
/// Returns `None` when cache routing is disabled. The directories live under a
/// root-owned mount, so the command uses `sudo` and tolerates failure the same
/// way the shared cache subdirectories do.
pub(crate) fn arm_targets_command(config: &SyncConfig, arm_names: &[&str]) -> Option<String> {
    if !config.route_build_caches {
        return None;
    }
    let mount = escape(config.volume_mount_path.as_str().into());
    let user = escape(config.ssh_user.as_str().into());
    let targets = arm_names
        .iter()
        .map(|name| {
            let path = Utf8Path::new(&config.volume_mount_path)
                .join("target")
                .join(name);
            escape(path.as_str().into()).into_owned()
        })
        .collect::<Vec<_>>()
        .join(" ");
    Some(format!(
        concat!(
            "if mountpoint -q {mount} 2>/dev/null; then ",
            "sudo mkdir -p {targets} 2>/dev/null && ",
            "sudo chown {user} {targets} 2>/dev/null || true; fi"
        ),
        mount = mount,
        targets = targets,
        user = user
    ))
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

#[cfg(test)]
mod tests {
    //! Rendering the staged source's `MRIYA_SOURCE_*` exports.

    use super::source_exports;
    use crate::provenance::SourceEnvironment;

    fn environment(commit: Option<&str>, dirty: Option<bool>, digest: &str) -> SourceEnvironment {
        SourceEnvironment {
            commit: commit.map(str::to_owned),
            dirty,
            tree_digest: digest.to_owned(),
        }
    }

    #[test]
    fn all_three_values_are_exported_with_shell_escaping() {
        let exports = source_exports(&environment(Some("abc'123"), Some(true), "sha256:abc"));

        assert!(
            exports.contains("export MRIYA_SOURCE_COMMIT='abc'\\''123'"),
            "{exports}"
        );
        assert!(
            exports.contains("export MRIYA_SOURCE_DIRTY=true"),
            "{exports}"
        );
        assert!(
            exports.contains("export MRIYA_SOURCE_DIGEST='sha256:abc'"),
            "{exports}"
        );
    }

    #[test]
    fn an_unreadable_working_tree_exports_an_empty_commit_and_unknown_dirty() {
        let exports = source_exports(&environment(None, None, "sha256:abc"));

        assert!(
            exports.contains("export MRIYA_SOURCE_COMMIT=''"),
            "{exports}"
        );
        assert!(
            exports.contains("export MRIYA_SOURCE_DIRTY=unknown"),
            "{exports}"
        );
    }

    #[test]
    fn a_clean_working_tree_exports_false_dirty_state() {
        let exports = source_exports(&environment(Some("abc123"), Some(false), "sha256:abc"));

        assert!(
            exports.contains("export MRIYA_SOURCE_DIRTY=false"),
            "{exports}"
        );
    }
}
