//! Local tree inspection for collection verification.
//!
//! Walks the received files below a declared prefix through a capability
//! directory handle, hashes each regular file with a fixed-size buffer, and
//! keeps raw name bytes as map keys so two distinct non-UTF-8 names cannot
//! collide. Symlinks are skipped, including one used as the prefix itself,
//! and a regular file declared as a prefix is hashed directly.

use std::{collections::BTreeMap, ffi::OsStr, io::Read, path::Path};

use cap_std::{ambient_authority, fs::Dir};
use sha2::{Digest, Sha256};

use super::verify::VerifyError;

/// Size of the fixed read buffer used to hash one file.
pub const HASH_BUFFER_BYTES: usize = 64 * 1024;

/// A local regular file's recorded facts.
pub(super) struct LocalFile {
    /// Size in bytes.
    pub(super) size_bytes: u64,
    /// Lowercase hexadecimal SHA-256 digest.
    pub(super) sha256: String,
}

/// Walks the local tree below `prefix`, hashing regular files and skipping
/// symlinks.
pub(super) fn collect_local(
    destination: &Path,
    prefix: &str,
) -> Result<BTreeMap<Vec<u8>, LocalFile>, VerifyError> {
    let root = Dir::open_ambient_dir(destination, ambient_authority())
        .map_err(|error| io_error(format!("cannot open destination: {error}")))?;
    let mut actual = BTreeMap::new();
    collect_prefix(&root, prefix.as_bytes(), &mut actual)?;
    Ok(actual)
}

/// Records the regular files reachable from `prefix`.
///
/// A symlink prefix is skipped, a regular-file prefix is hashed directly, and
/// a directory prefix is walked recursively.
fn collect_prefix(
    root: &Dir,
    prefix: &[u8],
    out: &mut BTreeMap<Vec<u8>, LocalFile>,
) -> Result<(), VerifyError> {
    let mut current = root.try_clone().map_err(|error| {
        io_error(format!(
            "cannot prepare the collected path `{}`: {error}",
            String::from_utf8_lossy(prefix)
        ))
    })?;
    let mut components = prefix.split(|byte| *byte == b'/').peekable();
    while let Some(component) = components.next() {
        let name = bytes_to_os_str(component);
        let is_last = components.peek().is_none();
        if !component_exists(&current, name)? {
            return Ok(());
        }
        if is_last {
            record_leaf(&current, name, prefix, out)?;
            return Ok(());
        }
        current = open_subdir(&current, name, prefix)?;
    }
    Ok(())
}

/// Checks one component without crossing symlinks.
///
/// Returns `false` when the component is absent or a symbolic link, so the
/// walk stops without hashing anything; `true` for a regular file or
/// directory.
fn component_exists(parent: &Dir, name: &OsStr) -> Result<bool, VerifyError> {
    let metadata = match parent.symlink_metadata(name) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(io_error(format!("cannot stat the collected path: {error}")));
        }
    };
    if metadata.is_symlink() {
        return Ok(false);
    }
    Ok(metadata.is_file() || metadata.is_dir())
}

/// Records the final component: hashes a file, or walks a directory.
fn record_leaf(
    parent: &Dir,
    name: &OsStr,
    prefix: &[u8],
    out: &mut BTreeMap<Vec<u8>, LocalFile>,
) -> Result<(), VerifyError> {
    let metadata = parent
        .symlink_metadata(name)
        .map_err(|error| io_error(format!("cannot stat the collected path: {error}")))?;
    if metadata.is_file() {
        out.insert(prefix.to_vec(), hash_entry(parent, name)?);
    } else if metadata.is_dir() {
        let dir = open_subdir(parent, name, prefix)?;
        walk(&dir, prefix, out)?;
    }
    Ok(())
}

/// Opens a subdirectory of `parent`, naming `prefix` in any error.
fn open_subdir(parent: &Dir, name: &OsStr, prefix: &[u8]) -> Result<Dir, VerifyError> {
    parent.open_dir(name).map_err(|error| {
        io_error(format!(
            "cannot open `{}`: {error}",
            String::from_utf8_lossy(prefix)
        ))
    })
}

/// Walks `dir` recursively, hashing regular files and skipping symlinks.
fn walk(
    dir: &Dir,
    prefix: &[u8],
    out: &mut BTreeMap<Vec<u8>, LocalFile>,
) -> Result<(), VerifyError> {
    let entries = dir
        .entries()
        .map_err(|error| io_error(format!("cannot read directory entries: {error}")))?;
    for entry_result in entries {
        let entry = entry_result
            .map_err(|error| io_error(format!("cannot read a directory entry: {error}")))?;
        let file_type = entry
            .file_type()
            .map_err(|error| io_error(format!("cannot read a file type: {error}")))?;
        if file_type.is_symlink() {
            continue;
        }
        let relative = join_prefix(prefix, &entry.file_name());
        if file_type.is_dir() {
            let child = entry
                .open_dir()
                .map_err(|error| io_error(format!("cannot open a subdirectory: {error}")))?;
            walk(&child, &relative, out)?;
        } else if file_type.is_file() {
            let local = hash_open_entry(&entry)?;
            out.insert(relative, local);
        }
    }
    Ok(())
}

/// Hashes one open directory entry, reading its size from its metadata.
fn hash_open_entry(entry: &cap_std::fs::DirEntry) -> Result<LocalFile, VerifyError> {
    let metadata = entry
        .metadata()
        .map_err(|error| io_error(format!("cannot read file metadata: {error}")))?;
    let file = entry
        .open()
        .map_err(|error| io_error(format!("cannot open a received file: {error}")))?;
    hash_opened(metadata.len(), file)
}

/// Opens and hashes a file named relative to `root`.
fn hash_entry(root: &Dir, relative: &OsStr) -> Result<LocalFile, VerifyError> {
    let metadata = root
        .metadata(relative)
        .map_err(|error| io_error(format!("cannot read file metadata: {error}")))?;
    let file = root
        .open(relative)
        .map_err(|error| io_error(format!("cannot open a received file: {error}")))?;
    hash_opened(metadata.len(), file)
}

/// Hashes an opened file and records its size.
fn hash_opened(size_bytes: u64, file: impl Read) -> Result<LocalFile, VerifyError> {
    let sha256 = hash_reader(file)
        .map_err(|error| io_error(format!("cannot hash a received file: {error}")))?;
    Ok(LocalFile { size_bytes, sha256 })
}

/// Joins a raw path prefix and a file name with `/`.
fn join_prefix(prefix: &[u8], name: &OsStr) -> Vec<u8> {
    let name_bytes = os_str_bytes(name);
    let mut joined = Vec::with_capacity(prefix.len() + 1 + name_bytes.len());
    joined.extend_from_slice(prefix);
    if !prefix.is_empty() {
        joined.push(b'/');
    }
    joined.extend_from_slice(&name_bytes);
    joined
}

/// Returns the raw bytes of an OS string.
#[cfg(unix)]
fn os_str_bytes(name: &OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt as _;
    name.as_bytes().to_vec()
}

/// Returns the bytes of an OS string, replacing non-UTF-8 sequences.
#[cfg(not(unix))]
fn os_str_bytes(name: &OsStr) -> Vec<u8> { name.to_string_lossy().into_owned().into_bytes() }

/// Views raw bytes as an OS string.
#[cfg(unix)]
fn bytes_to_os_str(bytes: &[u8]) -> &OsStr {
    use std::os::unix::ffi::OsStrExt as _;
    OsStr::from_bytes(bytes)
}

/// Views raw UTF-8 bytes as an OS string.
///
/// Non-Unix targets have no raw-byte path names; a validated prefix is UTF-8,
/// so the lossy conversion is exact for the only values this receives.
#[cfg(not(unix))]
fn bytes_to_os_str(bytes: &[u8]) -> &OsStr { OsStr::new(std::str::from_utf8(bytes).unwrap_or("")) }

/// Hashes `reader` with a fixed-size buffer.
///
/// The buffer is allocated once, so a file larger than the buffer is streamed
/// rather than read into memory.
fn hash_reader(mut reader: impl Read) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; HASH_BUFFER_BYTES];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        let chunk = buffer.get(..read).unwrap_or(&[]);
        hasher.update(chunk);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Builds an I/O verification error.
const fn io_error(message: String) -> VerifyError { VerifyError::Io { message } }
