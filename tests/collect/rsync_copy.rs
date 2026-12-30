//! No-follow copy and filter-rule parsing for the collection test double.
//!
//! Production collection transfers use a workspace-root rsync source with
//! anchored `--include=/<path>` and `--exclude=*` rules. The double reproduces
//! the boundary relevant parts of that shape: each component is checked
//! without following symlinks, a missing entry fails with rsync's status text,
//! and a symlink leaf is skipped without copying anything outside the
//! workspace.

use std::{ffi::OsString, io::Read as _};

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};

/// Extracts the declared path selected by anchored rsync include rules.
///
/// The production rule set includes each cumulative ancestor, then `/***` for
/// the declared path, then `--exclude=*`. The longest include before `/***` is
/// the declared path; backslash-escaped wildcard characters are unescaped to
/// recover the literal name.
pub(super) fn declared_path_from_filters(args: &[OsString]) -> Option<String> {
    let mut candidates: Vec<String> = args
        .iter()
        .filter_map(|arg| arg.to_str())
        .filter_map(|arg| arg.strip_prefix("--include="))
        .filter_map(|pattern| pattern.strip_suffix("/***"))
        .map(unescape_filter_pattern)
        .collect();
    candidates.retain(|candidate| !candidate.is_empty());
    candidates
        .pop()
        .map(|candidate| candidate.trim_start_matches('/').to_owned())
}

/// Removes rsync filter backslash escapes from a literal path.
fn unescape_filter_pattern(pattern: &str) -> String {
    let mut unescaped = String::with_capacity(pattern.len());
    let mut escaped = false;
    for character in pattern.chars() {
        if escaped {
            unescaped.push(character);
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else {
            unescaped.push(character);
        }
    }
    unescaped
}

/// Copies `relative` from `source_root` to `destination_root` without
/// following symlink components.
///
/// # Errors
///
/// Returns rsync-style command failure text when a component is missing, not
/// a directory, or is an intermediate symlink. A symlink leaf is skipped and
/// its destination parent directory is still created.
pub(super) fn copy_entry(
    source_root: &Utf8Path,
    destination_root: &Utf8Path,
    relative: &str,
    corrupt: Option<&str>,
) -> Result<(), String> {
    let normalized = relative.strip_prefix("./").unwrap_or(relative);
    if normalized.is_empty() {
        return Err(String::from("rsync: empty declared path"));
    }
    let root = Dir::open_ambient_dir(source_root, ambient_authority())
        .map_err(|error| format!("cannot open guest root: {error}"))?;
    let destination = Dir::open_ambient_dir(destination_root, ambient_authority())
        .map_err(|error| format!("cannot open destination: {error}"))?;
    let (parents, leaf) = split_entry(normalized)?;
    let current = open_intermediate(&root, &parents, normalized)?;
    let metadata = match current.symlink_metadata(leaf) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(link_stat(normalized, "No such file or directory"));
        }
        Err(error) => return Err(format!("cannot stat {normalized}: {error}")),
    };
    if metadata.is_symlink() {
        ensure_parent(&destination, normalized)?;
        return Ok(());
    }
    if metadata.is_file() {
        let source = CopySource {
            parent: &current,
            leaf,
            normalized,
            corrupt,
        };
        copy_regular_file(&source, &destination)?;
        return Ok(());
    }
    if metadata.is_dir() {
        destination
            .create_dir_all(normalized)
            .map_err(|error| format!("cannot create {normalized}: {error}"))?;
        let dir = current
            .open_dir(leaf)
            .map_err(|error| format!("cannot open {normalized}: {error}"))?;
        copy_dir_entries(&dir, normalized, corrupt, &destination)?;
    }
    Ok(())
}

/// Creates the destination parent of a skipped symlink leaf when needed.
fn ensure_parent(destination: &Dir, normalized: &str) -> Result<(), String> {
    let Some(parent) = Utf8Path::new(normalized).parent() else {
        return Ok(());
    };
    if parent.as_str().is_empty() {
        return Ok(());
    }
    destination
        .create_dir_all(parent)
        .map_err(|error| format!("cannot create {parent}: {error}"))
}

/// Copies one regular leaf file into the destination.
fn copy_regular_file(source: &CopySource<'_>, destination: &Dir) -> Result<(), String> {
    let mut file = source
        .parent
        .open(source.leaf)
        .map_err(|error| format!("cannot read {}: {error}", source.normalized))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read {}: {error}", source.normalized))?;
    copy_file_bytes(destination, source.normalized, bytes, source.corrupt)
}

/// The source leaf and destination key for one regular-file copy.
struct CopySource<'a> {
    /// Directory holding the leaf.
    parent: &'a Dir,
    /// Leaf file name below `parent`.
    leaf: &'a str,
    /// Normalized relative path used in messages and the destination.
    normalized: &'a str,
    /// Corruption hook selecting one relative path.
    corrupt: Option<&'a str>,
}

/// Splits a normalized entry into intermediate components and its leaf.
fn split_entry(normalized: &str) -> Result<(Vec<&str>, &str), String> {
    let mut components: Vec<&str> = normalized.split('/').collect();
    let leaf = components
        .pop()
        .ok_or_else(|| String::from("rsync: empty declared path"))?;
    Ok((components, leaf))
}

/// Opens each intermediate component without following symlinks.
fn open_intermediate(root: &Dir, parents: &[&str], normalized: &str) -> Result<Dir, String> {
    let mut current = root
        .try_clone()
        .map_err(|error| format!("cannot open guest root: {error}"))?;
    for component in parents {
        current = open_intermediate_component(&current, component, normalized)?;
    }
    Ok(current)
}

/// Opens one intermediate directory, refusing absent, non-directory and
/// symlink components with rsync's status text.
fn open_intermediate_component(
    parent: &Dir,
    component: &str,
    normalized: &str,
) -> Result<Dir, String> {
    let metadata = match parent.symlink_metadata(component) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(link_stat(normalized, "No such file or directory"));
        }
        Err(error) => return Err(format!("cannot stat {component}: {error}")),
    };
    if metadata.is_symlink() {
        return Err(link_stat(normalized, "Too many levels of symbolic links"));
    }
    if !metadata.is_dir() {
        return Err(link_stat(normalized, "Not a directory"));
    }
    parent
        .open_dir(component)
        .map_err(|error| format!("cannot open {component}: {error}"))
}

/// Builds an rsync `link_stat` failure message.
fn link_stat(relative: &str, reason: &str) -> String {
    format!("rsync: link_stat \"{relative}\" failed: {reason}")
}

/// Writes one file into the destination with any corruption hook applied.
fn copy_file_bytes(
    destination: &Dir,
    relative: &str,
    bytes: Vec<u8>,
    corrupt: Option<&str>,
) -> Result<(), String> {
    if let Some(parent) = Utf8Path::new(relative).parent()
        && !parent.as_str().is_empty()
    {
        destination
            .create_dir_all(parent)
            .map_err(|error| format!("cannot create {parent}: {error}"))?;
    }
    let copied = maybe_corrupt(bytes, relative, corrupt);
    destination
        .write(relative, &copied)
        .map_err(|error| format!("cannot write {relative}: {error}"))
}

/// Recursively copies regular files and directories, skipping symlinks.
fn copy_dir_entries(
    source: &Dir,
    relative: &str,
    corrupt: Option<&str>,
    destination: &Dir,
) -> Result<(), String> {
    for entry_result in source
        .entries()
        .map_err(|error| format!("cannot read {relative}: {error}"))?
    {
        let entry = entry_result.map_err(|error| format!("cannot read entry: {error}"))?;
        let file_type = entry
            .file_type()
            .map_err(|error| format!("cannot stat entry: {error}"))?;
        if file_type.is_symlink() {
            continue;
        }
        let name = entry
            .file_name()
            .map_err(|error| format!("entry name is not UTF-8: {error}"))?;
        let child = format!("{relative}/{name}");
        if file_type.is_dir() {
            destination
                .create_dir_all(&child)
                .map_err(|error| format!("cannot create {child}: {error}"))?;
            let child_dir = entry
                .open_dir()
                .map_err(|error| format!("cannot open {child}: {error}"))?;
            copy_dir_entries(&child_dir, &child, corrupt, destination)?;
        } else if file_type.is_file() {
            let mut bytes = Vec::new();
            let mut file = entry
                .open()
                .map_err(|error| format!("cannot open {child}: {error}"))?;
            file.read_to_end(&mut bytes)
                .map_err(|error| format!("cannot read {child}: {error}"))?;
            copy_file_bytes(destination, &child, bytes, corrupt)?;
        }
    }
    Ok(())
}

/// Flips the first byte of `bytes` when `relative` matches the corruption
/// hook. An empty file becomes a single corrupted byte.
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
