//! The canonical tree walk.
//!
//! Kept apart from the digest types so each file reads as one concern: this
//! module records entries without following symlinks, and the parent module
//! turns the sorted list into a digest.

use std::io::Read;

use camino::Utf8Path;
use cap_std::fs_utf8::Dir;
use sha2::{Digest as _, Sha256};

use super::{EntryKind, ProvenanceError, TreeEntry, digest::hex};

/// Recursively records every entry below `dir`.
pub(crate) fn walk(
    dir: &Dir,
    prefix: &str,
    entries: &mut Vec<TreeEntry>,
) -> Result<(), ProvenanceError> {
    let read_dir = dir.read_dir(".").map_err(|err| ProvenanceError::Walk {
        path: Utf8Path::new(prefix).to_path_buf(),
        message: err.to_string(),
    })?;

    for entry_result in read_dir {
        let entry = entry_result.map_err(|err| ProvenanceError::Walk {
            path: Utf8Path::new(prefix).to_path_buf(),
            message: err.to_string(),
        })?;
        let name = entry.file_name().map_err(|err| ProvenanceError::Walk {
            path: Utf8Path::new(prefix).to_path_buf(),
            message: format!("entry name is not valid UTF-8: {err}"),
        })?;
        record_entry(
            WalkEntry {
                dir,
                prefix,
                name: &name,
                entry: &entry,
            },
            entries,
        )?;
    }

    Ok(())
}

/// One directory entry the walk is recording.
#[derive(Clone, Copy)]
struct WalkEntry<'a> {
    /// Directory the entry belongs to.
    dir: &'a Dir,
    /// Path prefix shared by every entry in that directory.
    prefix: &'a str,
    /// Bare entry name.
    name: &'a str,
    /// The entry itself.
    entry: &'a cap_std::fs_utf8::DirEntry,
}

/// Records one entry, recursing into a directory after recording it.
fn record_entry(
    context: WalkEntry<'_>,
    entries: &mut Vec<TreeEntry>,
) -> Result<(), ProvenanceError> {
    let relative = context.name.to_owned();
    let path = join_prefix(context.prefix, &relative);

    // `symlink_metadata` is the capability API's stat without following a
    // link, so a symlink is recorded as a link rather than as its target.
    let metadata =
        context
            .dir
            .symlink_metadata(&relative)
            .map_err(|err| ProvenanceError::Walk {
                path: Utf8Path::new(&path).to_path_buf(),
                message: err.to_string(),
            })?;
    let mode = permission_bits(&metadata);
    let kind = entry_kind(context.entry, &path)?;
    let tree_entry = describe_entry(
        context.dir,
        EntryFacts {
            relative: &relative,
            path: &path,
            kind,
            mode,
        },
    )?;
    entries.push(tree_entry);

    if kind == EntryKind::Directory {
        let subdir = context
            .dir
            .open_dir(&relative)
            .map_err(|err| ProvenanceError::Walk {
                path: Utf8Path::new(&path).to_path_buf(),
                message: err.to_string(),
            })?;
        walk(&subdir, &path, entries)?;
    }

    Ok(())
}

/// Joins a parent prefix and a bare entry name into a tree path.
fn join_prefix(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    }
}

/// The facts about one entry that its digest record needs.
#[derive(Clone, Copy)]
struct EntryFacts<'a> {
    /// Bare name the entry has inside its directory.
    relative: &'a str,
    /// Full path the record reports.
    path: &'a str,
    /// Kind established without following a symlink.
    kind: EntryKind,
    /// Permission bits, already masked to the portable range.
    mode: u32,
}

/// Builds the digest record for one entry of a known kind.
///
/// A file is hashed, a symlink records its target, and any other kind records
/// neither: there is nothing hashed to cite, so the record leaves those fields
/// empty rather than implying content it never read.
fn describe_entry(dir: &Dir, facts: EntryFacts<'_>) -> Result<TreeEntry, ProvenanceError> {
    let EntryFacts {
        relative,
        path,
        kind,
        mode,
    } = facts;
    match kind {
        EntryKind::File => {
            let (sha256, size) = hash_file(dir, relative)?;
            Ok(TreeEntry {
                path: path.to_owned(),
                kind,
                mode,
                size,
                sha256: Some(sha256),
                target: None,
            })
        }
        EntryKind::Symlink => {
            let target = dir
                .read_link_contents(relative)
                .map_err(|err| ProvenanceError::Walk {
                    path: Utf8Path::new(path).to_path_buf(),
                    message: err.to_string(),
                })?;
            Ok(TreeEntry {
                path: path.to_owned(),
                kind,
                mode,
                size: u64::try_from(target.as_str().len()).unwrap_or(u64::MAX),
                sha256: None,
                target: Some(target.into_string()),
            })
        }
        EntryKind::Directory | EntryKind::Other => Ok(TreeEntry {
            path: path.to_owned(),
            kind,
            mode,
            size: 0,
            sha256: None,
            target: None,
        }),
    }
}

/// Classifies an entry without following a symlink.
///
/// A special entry that is neither file, directory nor symlink stays `Other`
/// rather than being guessed to be a file: its contents were never hashed, so
/// calling it a file would overstate what the digest covers.
fn entry_kind(
    entry: &cap_std::fs_utf8::DirEntry,
    path: &str,
) -> Result<EntryKind, ProvenanceError> {
    let file_type = entry.file_type().map_err(|err| ProvenanceError::Walk {
        path: Utf8Path::new(path).to_path_buf(),
        message: err.to_string(),
    })?;
    if file_type.is_symlink() {
        return Ok(EntryKind::Symlink);
    }
    if file_type.is_dir() {
        return Ok(EntryKind::Directory);
    }
    if file_type.is_file() {
        return Ok(EntryKind::File);
    }
    Ok(EntryKind::Other)
}

/// Returns the Unix permission bits, or `0` when the platform does not expose
/// them.
pub(super) fn permission_bits(metadata: &cap_std::fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use cap_std::fs::PermissionsExt as _;
        metadata.permissions().mode() & 0o7777
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        0
    }
}

/// Hashes one regular file below `dir`, returning its digest and size.
///
/// The size comes from the opened handle rather than a separate stat, so a
/// replacement between two lookups cannot pair one file's length with another
/// file's digest.
fn hash_file(dir: &Dir, path: &str) -> Result<(String, u64), ProvenanceError> {
    let mut file = dir.open(path).map_err(|err| ProvenanceError::Walk {
        path: Utf8Path::new(path).to_path_buf(),
        message: err.to_string(),
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 8192];
    let mut size = 0_u64;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|err| ProvenanceError::Walk {
                path: Utf8Path::new(path).to_path_buf(),
                message: err.to_string(),
            })?;
        if read == 0 {
            break;
        }
        let chunk = buffer.get(..read).ok_or_else(|| ProvenanceError::Walk {
            path: Utf8Path::new(path).to_path_buf(),
            message: String::from("read reported more bytes than the buffer holds"),
        })?;
        hasher.update(chunk);
        size = size.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
    }
    Ok((format!("sha256:{}", hex(&hasher.finalize())), size))
}
