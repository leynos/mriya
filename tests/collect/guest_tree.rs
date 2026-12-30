//! Filesystem helpers for the collection test double.
//!
//! The double maps the guest workspace to a temporary directory. These helpers
//! rewrite a remote rsync operand and guarded workspace root into that
//! temporary tree, open the guest root through a capability handle, and
//! rewrite the per-run guest digest paths into it.

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};
use mriya::sync::{CommandOutput, SyncError};
use shell_escape::unix::escape;

/// Host prefix of the guest digest listing path.
pub(super) const DIGEST_PREFIX: &str = "/tmp/mriya-collect-";

/// Builds a successful command output.
pub(super) fn success() -> CommandOutput {
    CommandOutput {
        code: Some(0),
        ..CommandOutput::default()
    }
}

/// Reports whether `command` is the guest digest directory setup command.
pub(super) fn is_digest_setup(command: &str) -> bool {
    command.starts_with("mkdir -- /tmp/mriya-collect-")
}

/// Reports whether `command` is the guest digest directory cleanup command.
pub(super) fn is_digest_cleanup(command: &str) -> bool {
    command.starts_with("rm -rf -- /tmp/mriya-collect-")
}

/// Reports whether `command` is the early workspace boundary check.
///
/// The digest command also mentions a symbolic link component but starts with
/// a `find` expression, so the two commands are distinguished by their shell
/// shape rather than by that shared phrase.
pub(super) fn is_boundary_check(command: &str) -> bool {
    command.contains("for prefix in ") && command.contains("[ -L \"$prefix\" ]")
}

/// Reports whether `command` is the workspace root digest walk.
pub(super) fn is_digest_command(command: &str) -> bool {
    command.contains("find . -mindepth 1") && command.contains("sha256sum")
}

/// Rewrites each `/tmp/mriya-collect-` prefix in `command` to the guest tree.
pub(super) fn rewrite_digest_paths(command: &str, guest_tmp: &str) -> String {
    let quoted = shell_quote(&format!("{guest_tmp}/mriya-collect-"));
    command.replace(DIGEST_PREFIX, &quoted)
}

/// Rewrites the guarded workspace root in `command` or an rsync-path wrapper
/// from the configured remote path to the temporary guest workspace.
///
/// Production builds both guards with `shell_escape`, so replacing the exact
/// escaped root operand keeps every other character of the command intact.
pub(super) fn rewrite_workspace_root(
    command: &str,
    remote_path: &str,
    guest_root: &Utf8Path,
) -> String {
    let normalized = normalize_workspace_path(remote_path);
    let escaped_normalized = escape(normalized.as_str().into());
    let old_root = format!("root={escaped_normalized};");
    let new_root = format!("root={};", escape(guest_root.as_str().into()));
    command
        .replace(&old_root, &new_root)
        .replace(
            &format!(" mriya {escaped_normalized}"),
            &format!(" mriya {}", escape(guest_root.as_str().into())),
        )
        .replace("cd . || exit 1;", "")
}

/// Normalizes a configured remote workspace path like production collection.
pub(super) fn normalize_workspace_path(remote_path: &str) -> String {
    let trimmed = remote_path.trim_end_matches('/');
    let is_absolute = trimmed.starts_with('/');
    let components: Vec<&str> = trimmed
        .split('/')
        .filter(|component| !component.is_empty() && *component != ".")
        .collect();
    if is_absolute {
        format!("/{}", components.join("/"))
    } else if components.is_empty() {
        String::from(".")
    } else {
        components.join("/")
    }
}

/// Single-quotes `value` for a POSIX shell.
pub(super) fn shell_quote(value: &str) -> String { format!("'{}'", value.replace('\'', "'\\''")) }

/// Opens the temporary guest root through a capability handle.
pub(super) fn open_guest(root: &Utf8Path) -> Result<Dir, SyncError> {
    Dir::open_ambient_dir(root, ambient_authority()).map_err(|error| guest_error(&error))
}

/// Maps an I/O failure to a spawn error naming the fixture.
pub(super) fn guest_error(error: &std::io::Error) -> SyncError {
    SyncError::Spawn {
        program: String::from("fs-runner"),
        message: error.to_string(),
    }
}
