//! Guest-side checks that refuse symlink-aliased transfer paths.
//!
//! The cache exclusion compares guest paths lexically. A workspace or cache
//! mount path that resolves through a symbolic link could hide the mounted
//! cache from that comparison, so the transfer and mount scripts resolve both
//! paths on the guest before relying on the exclusion.

use shell_escape::unix::escape;

use super::remote_command::normalize_guest_path;

/// Builds the guest-side shell checks that refuse an aliased workspace or
/// cache mount path.
///
/// Both configured guest paths are resolved with `readlink -m` (falling back to
/// `readlink -f`) and compared with their lexically normalized spellings. An
/// aliased workspace or an aliased mount path could otherwise make the lexical
/// cache exclusion miss the mounted cache and let rsync `--delete` remove its
/// contents. Equivalent spellings such as `/work/.` and `/work//` pass.
/// `readlink -m` tolerates components that do not exist yet, because rsync
/// creates the workspace; `-f` is the fallback on guests without `-m`.
///
/// When an alias is found the guard prints a machine-readable status line and a
/// diagnostic on standard error, then exits with `alias_exit_status`. The mount
/// script exits zero so its status-line protocol reports the refusal; direct
/// transfers use a non-zero status so the caller can distinguish a refusal from
/// a successful check.
pub(crate) fn guest_alias_guard_script(
    workspace_path: &str,
    mount_path: &str,
    alias_exit_status: i32,
) -> String {
    let workspace = escape(workspace_path.into());
    let expected_workspace = escape(normalize_guest_path(workspace_path).into());
    let mount = escape(mount_path.into());
    let expected_mount = escape(normalize_guest_path(mount_path).into());
    format!(
        concat!(
            "mriya_workspace={workspace}\n",
            "mriya_resolved=$(readlink -m \"$mriya_workspace\" 2>/dev/null || ",
            "readlink -f \"$mriya_workspace\" 2>/dev/null || true)\n",
            "if [ \"$mriya_resolved\" != {expected_workspace} ]; then\n",
            "  printf 'mriya: workspace %s resolves to %s; refusing to sync into an aliased path\\n' ",
            "\"$mriya_workspace\" \"$mriya_resolved\" >&2\n",
            "  echo \"MRIYA_CACHE_STATUS=workspace-aliased\"\n",
            "  exit {alias_exit_status}\n",
            "fi\n",
            "mriya_mount={mount}\n",
            "mriya_mount_resolved=$(readlink -m \"$mriya_mount\" 2>/dev/null || ",
            "readlink -f \"$mriya_mount\" 2>/dev/null || true)\n",
            "if [ \"$mriya_mount_resolved\" != {expected_mount} ]; then\n",
            "  printf 'mriya: cache mount path %s resolves to %s; refusing to sync through an aliased path\\n' ",
            "\"$mriya_mount\" \"$mriya_mount_resolved\" >&2\n",
            "  echo \"MRIYA_CACHE_STATUS=mount-aliased\"\n",
            "  exit {alias_exit_status}\n",
            "fi\n",
        ),
        workspace = workspace,
        expected_workspace = expected_workspace,
        mount = mount,
        expected_mount = expected_mount,
        alias_exit_status = alias_exit_status,
    )
}

/// Reports whether `stdout` carries the cache status token `status`.
///
/// The guard and mount scripts emit status lines on their own line, so a
/// workload string that merely contains a token must not match.
pub(super) fn stdout_reports_status(stdout: &str, status: &str) -> bool {
    let expected = format!("MRIYA_CACHE_STATUS={status}");
    stdout.lines().any(|line| line.trim() == expected)
}
