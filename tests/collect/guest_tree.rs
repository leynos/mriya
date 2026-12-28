//! Filesystem helpers for the collection test double.
//!
//! The double maps the guest workspace to a temporary directory. These helpers
//! map a remote rsync operand to a guest path (unescaping `-s` wildcard
//! escapes), open the guest root through a capability handle, and copy the
//! guest tree byte for byte into the local destination with an optional
//! corruption hook.

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};
use mriya::sync::{CommandOutput, SyncError};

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

/// Reports whether `command` is the workspace boundary check.
pub(super) fn is_boundary_check(command: &str) -> bool {
    command.contains("symbolic link component")
}

/// Rewrites each `/tmp/mriya-collect-` prefix in `command` to the guest tree.
///
/// The rewritten prefix is shell-escaped as one single-quoted operand; the
/// remaining suffix (`<run-id>/<index>.sha256`) contains only characters the
/// shell leaves untouched, so concatenating it after the quoted prefix yields
/// the intended absolute path.
pub(super) fn rewrite_digest_paths(command: &str, guest_tmp: &str) -> String {
    let quoted = shell_quote(&format!("{guest_tmp}/mriya-collect-"));
    let inner = command.split_once(" && ").map_or(command, |(_, rest)| rest);
    inner.replace(DIGEST_PREFIX, &quoted)
}

/// Single-quotes `value` for a POSIX shell.
pub(super) fn shell_quote(value: &str) -> String { format!("'{}'", value.replace('\'', "'\\''")) }

/// Removes rsync wildcard escapes so the literal guest name remains.
///
/// Mirrors the remote rsync's `-s` handling: a backslash before `*`, `?` or
/// `[` requests the literal character. A backslash before any other character
/// is kept as-is.
pub(super) fn unescape_glob(operand: &str) -> String {
    let mut out = String::with_capacity(operand.len());
    let mut chars = operand.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && chars
                .peek()
                .is_some_and(|next| matches!(next, '*' | '?' | '['))
        {
            if let Some(escaped) = chars.next() {
                out.push(escaped);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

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

/// Copies `source_root.join(relative)` to `destination_root.join(relative)`.
pub(super) fn copy_relative(
    source_root: &Utf8Path,
    destination_root: &Utf8Path,
    relative: &str,
    corrupt: Option<&str>,
) -> Result<(), String> {
    let source = source_root.join(relative);
    if !source.exists() {
        return Err(format!(
            "rsync: link_stat {relative} failed: No such file or directory"
        ));
    }
    let dest_dir = Dir::open_ambient_dir(destination_root, ambient_authority())
        .map_err(|error| format!("cannot open destination: {error}"))?;
    if source.is_file() {
        let source_parent = source.parent().unwrap_or_else(|| Utf8Path::new("."));
        let name = source.file_name().unwrap_or("file");
        let source_dir = Dir::open_ambient_dir(source_parent, ambient_authority())
            .map_err(|error| format!("cannot open {source_parent}: {error}"))?;
        let bytes = source_dir
            .read(name)
            .map_err(|error| format!("cannot read {relative}: {error}"))?;
        let copied = maybe_corrupt(bytes, relative, corrupt);
        if let Some(parent) = Utf8Path::new(relative).parent()
            && !parent.as_str().is_empty()
        {
            dest_dir
                .create_dir_all(parent)
                .map_err(|error| format!("cannot create {parent}: {error}"))?;
        }
        dest_dir
            .write(relative, &copied)
            .map_err(|error| format!("cannot write {relative}: {error}"))?;
        return Ok(());
    }
    if !relative.is_empty() {
        dest_dir
            .create_dir_all(relative)
            .map_err(|error| format!("cannot create directory {relative}: {error}"))?;
    }
    copy_dir_entries(&source, relative, corrupt, &dest_dir)
}

/// Recursively copies a directory's regular files and subdirectories.
fn copy_dir_entries(
    source: &Utf8Path,
    relative: &str,
    corrupt: Option<&str>,
    dest_dir: &Dir,
) -> Result<(), String> {
    let src_dir = Dir::open_ambient_dir(source, ambient_authority())
        .map_err(|error| format!("cannot open {source}: {error}"))?;
    for entry_result in src_dir
        .entries()
        .map_err(|error| format!("cannot read {source}: {error}"))?
    {
        let entry =
            entry_result.map_err(|error| format!("cannot read entry in {source}: {error}"))?;
        let file_type = entry
            .file_type()
            .map_err(|error| format!("cannot stat entry: {error}"))?;
        let name = entry
            .file_name()
            .map_err(|error| format!("entry name is not UTF-8: {error}"))?;
        let child_relative = if relative.is_empty() {
            name.clone()
        } else {
            format!("{relative}/{name}")
        };
        if file_type.is_dir() {
            dest_dir
                .create_dir_all(&child_relative)
                .map_err(|error| format!("cannot create {child_relative}: {error}"))?;
            copy_dir_entries(&source.join(&name), &child_relative, corrupt, dest_dir)?;
        } else if file_type.is_file() {
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(
                &mut entry
                    .open()
                    .map_err(|error| format!("cannot open {child_relative}: {error}"))?,
                &mut bytes,
            )
            .map_err(|error| format!("cannot read {child_relative}: {error}"))?;
            let copied = maybe_corrupt(bytes, &child_relative, corrupt);
            dest_dir
                .write(&child_relative, &copied)
                .map_err(|error| format!("cannot write {child_relative}: {error}"))?;
        }
    }
    Ok(())
}

/// Flips the first byte of `bytes` when `relative` matches the corruption
/// hook. An empty file is replaced with a single byte so the corruption is
/// always observable.
fn maybe_corrupt(mut bytes: Vec<u8>, relative: &str, corrupt: Option<&str>) -> Vec<u8> {
    if corrupt != Some(relative) {
        return bytes;
    }
    if let Some(first) = bytes.first_mut() {
        *first ^= 0xff;
    } else {
        bytes.push(0xff);
    }
    bytes
}

/// Returns the `<workspace>/./` prefixes that map to the guest root.
///
/// An absolute workspace is matched both as written and with its lexical `.`
/// components removed, because the production collection operand normalizes
/// them before adding the `/./` anchor. A relative `.` workspace keeps the
/// relative prefix `././`; a root workspace maps to `/./`.
pub(super) fn workspace_prefixes(remote_path: &str) -> Vec<String> {
    let trimmed = remote_path.trim_end_matches('/');
    let is_absolute = trimmed.starts_with('/');
    let components: Vec<&str> = trimmed
        .split('/')
        .filter(|component| !component.is_empty() && *component != ".")
        .collect();
    let normalized = match (is_absolute, components.is_empty()) {
        (true, true) => String::from("/"),
        (true, false) => format!("/{}", components.join("/")),
        (false, true) => String::from("."),
        (false, false) => components.join("/"),
    };
    let normalized_prefix = if normalized == "/" {
        String::from("/./")
    } else {
        format!("{normalized}/./")
    };
    let raw_prefix = if trimmed.is_empty() {
        String::from("./")
    } else {
        format!("{trimmed}/./")
    };
    vec![normalized_prefix, raw_prefix]
}
