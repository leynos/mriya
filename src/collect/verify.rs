//! Streaming SHA-256 verification of collected files.
//!
//! The guest produces one NUL-delimited `sha256sum --zero` listing per
//! collected path. Each received regular file is hashed locally through a
//! capability directory handle with a fixed-size read buffer, so large files
//! use bounded memory, and the two sets are compared. Symlinks are never
//! followed: `find -type f` excludes them on the guest, and the local walk
//! skips them too. A file name that is not valid UTF-8 is reported as an
//! explicit verification failure rather than silently dropped.

use std::{collections::BTreeMap, ffi::OsStr, io::Read, path::Path};

use cap_std::{ambient_authority, fs::Dir};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::compare::{compare, display_path};

/// Size of the fixed read buffer used to hash one file.
pub const HASH_BUFFER_BYTES: usize = 64 * 1024;

/// Length of a lowercase hexadecimal SHA-256 digest.
const SHA256_HEX_LENGTH: usize = 64;

/// Errors raised while parsing a digest listing or reading the destination.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum VerifyError {
    /// A record did not have the expected `<hex>  ./<name>` shape.
    #[error("digest listing record {record} is malformed: {reason}")]
    MalformedRecord {
        /// Zero-based index of the malformed record.
        record: usize,
        /// What was wrong with the record.
        reason: String,
    },
    /// A local filesystem operation needed for verification failed.
    #[error("failed to verify collected files: {message}")]
    Io {
        /// What failed and why.
        message: String,
    },
}

/// One reference digest parsed from the guest listing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DigestEntry {
    /// Lowercase hexadecimal SHA-256 digest.
    pub sha256: String,
    /// File path relative to the destination root, as raw bytes.
    pub name: Vec<u8>,
}

/// The result of comparing one collected path against its digest listing.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum VerificationStatus {
    /// Every expected file arrived with the expected digest and no unexpected
    /// file was found.
    Verified,
    /// The received files do not match the guest listing, or a name could not
    /// be represented.
    Mismatch,
    /// No reference digest was available, so integrity could not be checked.
    Unavailable,
}

/// One received regular file recorded in a verification result.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileEntry {
    /// Path relative to the collection destination.
    pub path: String,
    /// Size in bytes as reported by the local filesystem.
    pub size_bytes: u64,
    /// Lowercase hexadecimal SHA-256 digest of the received bytes.
    pub sha256: String,
}

/// The verification outcome for one collected path.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VerificationResult {
    /// Overall status.
    pub status: VerificationStatus,
    /// Why verification could not be confirmed, when `status` is not
    /// [`VerificationStatus::Verified`].
    pub reason: Option<String>,
    /// Files whose local digest differs from the guest digest.
    pub differing: Vec<String>,
    /// Expected files that are absent locally.
    pub missing: Vec<String>,
    /// Local files the guest listing did not name.
    pub unexpected: Vec<String>,
    /// Every received regular file with its size and digest.
    pub files: Vec<FileEntry>,
}

impl VerificationResult {
    /// Builds an `unavailable` result carrying `reason` and any local files
    /// that were still hashed.
    #[must_use]
    pub fn unavailable(reason: impl Into<String>, files: Vec<FileEntry>) -> Self {
        Self {
            status: VerificationStatus::Unavailable,
            reason: Some(reason.into()),
            differing: Vec::new(),
            missing: Vec::new(),
            unexpected: Vec::new(),
            files,
        }
    }
}

/// Parses a NUL-delimited `sha256sum --zero` listing.
///
/// Each record is `<64 hex>  ./<name>`, terminated by NUL. The leading `./` is
/// stripped so the name is relative to the destination root. Names are kept as
/// bytes so a non-UTF-8 name can be reported explicitly rather than lost.
///
/// # Errors
///
/// Returns [`VerifyError::MalformedRecord`] when a non-empty record lacks the
/// digest, separator or `./` prefix.
pub fn parse_digest_listing(bytes: &[u8]) -> Result<Vec<DigestEntry>, VerifyError> {
    let mut entries = Vec::new();
    for (record_index, record) in bytes
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
        .enumerate()
    {
        entries.push(parse_record(record, record_index)?);
    }
    Ok(entries)
}

/// Parses one NUL-free digest record.
fn parse_record(record: &[u8], record_index: usize) -> Result<DigestEntry, VerifyError> {
    let Some(hex_bytes) = record.get(..SHA256_HEX_LENGTH) else {
        return Err(malformed(
            record_index,
            "digest is shorter than 64 characters",
        ));
    };
    let Some(sha256) = decode_hex(hex_bytes) else {
        return Err(malformed(record_index, "digest is not hexadecimal"));
    };
    let Some(rest) = record.get(SHA256_HEX_LENGTH..) else {
        return Err(malformed(
            record_index,
            "record is truncated after the digest",
        ));
    };
    let Some(name_with_dot) = rest.strip_prefix(b"  ") else {
        return Err(malformed(
            record_index,
            "digest must be followed by two spaces and a file name",
        ));
    };
    let Some(name) = name_with_dot.strip_prefix(b"./") else {
        return Err(malformed(record_index, "file name must start with `./`"));
    };
    Ok(DigestEntry {
        sha256,
        name: name.to_vec(),
    })
}

/// Builds a malformed-record error.
fn malformed(record: usize, reason: &str) -> VerifyError {
    VerifyError::MalformedRecord {
        record,
        reason: reason.to_owned(),
    }
}

/// Lowercases 64 hexadecimal ASCII bytes, or returns `None` when any byte is
/// not a hexadecimal digit.
fn decode_hex(hex_bytes: &[u8]) -> Option<String> {
    let mut decoded = String::with_capacity(SHA256_HEX_LENGTH);
    for byte in hex_bytes {
        if !byte.is_ascii_hexdigit() {
            return None;
        }
        decoded.push(char::from(byte.to_ascii_lowercase()));
    }
    Some(decoded)
}

/// Verifies the files under `prefix` in `destination` against `listing`.
///
/// `prefix` is the normalized declared path relative to the destination root.
/// The listing names files relative to the same root. Files are hashed with a
/// fixed-size buffer, symlinks are skipped, and a non-UTF-8 file name on
/// either side yields a `Mismatch` result with an explicit reason.
///
/// # Errors
///
/// Returns [`VerifyError::MalformedRecord`] when the listing cannot be parsed,
/// or [`VerifyError::Io`] when the destination cannot be read.
pub fn verify_collected(
    destination: &Path,
    prefix: &str,
    listing: &[u8],
) -> Result<VerificationResult, VerifyError> {
    let expected_entries = parse_digest_listing(listing)?;
    let root = Dir::open_ambient_dir(destination, ambient_authority())
        .map_err(|error| io_error(format!("cannot open destination: {error}")))?;
    let mut actual = BTreeMap::new();
    if root.is_dir(prefix) {
        let prefix_dir = root
            .open_dir(prefix)
            .map_err(|error| io_error(format!("cannot open `{prefix}`: {error}")))?;
        walk(&prefix_dir, prefix, &mut actual)?;
    }
    Ok(compare(expected_entries, &actual))
}

/// A local regular file's recorded facts.
pub(super) struct LocalFile {
    /// Size in bytes.
    pub(super) size_bytes: u64,
    /// Lowercase hexadecimal SHA-256 digest.
    pub(super) sha256: String,
}

/// Walks `dir` recursively, hashing regular files and skipping symlinks.
fn walk(
    dir: &Dir,
    prefix: &str,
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
        let name = entry.file_name();
        if file_type.is_symlink() {
            continue;
        }
        let relative = join_prefix(prefix, &name);
        if file_type.is_dir() {
            let child = entry
                .open_dir()
                .map_err(|error| io_error(format!("cannot open a subdirectory: {error}")))?;
            walk(&child, &relative, out)?;
        } else if file_type.is_file() {
            let metadata = entry
                .metadata()
                .map_err(|error| io_error(format!("cannot read file metadata: {error}")))?;
            let file = entry
                .open()
                .map_err(|error| io_error(format!("cannot open a received file: {error}")))?;
            let sha256 = hash_reader(file)
                .map_err(|error| io_error(format!("cannot hash a received file: {error}")))?;
            out.insert(
                relative.into_bytes(),
                LocalFile {
                    size_bytes: metadata.len(),
                    sha256,
                },
            );
        }
    }
    Ok(())
}

/// Joins a path prefix and a file name with `/`.
fn join_prefix(prefix: &str, name: &OsStr) -> String {
    format!("{prefix}/{}", name.to_string_lossy())
}

/// Hashes every local regular file under `prefix` in `destination`.
///
/// Used when no guest digest listing is available, so the manifest still
/// records each received file's size and digest.
///
/// # Errors
///
/// Returns [`VerifyError::Io`] when the destination or a file cannot be read.
pub fn list_local_files(destination: &Path, prefix: &str) -> Result<Vec<FileEntry>, VerifyError> {
    let root = Dir::open_ambient_dir(destination, ambient_authority())
        .map_err(|error| io_error(format!("cannot open destination: {error}")))?;
    let mut actual = BTreeMap::new();
    if root.is_dir(prefix) {
        let prefix_dir = root
            .open_dir(prefix)
            .map_err(|error| io_error(format!("cannot open `{prefix}`: {error}")))?;
        walk(&prefix_dir, prefix, &mut actual)?;
    }
    Ok(actual
        .into_iter()
        .filter_map(|(name, local)| {
            display_path(&name).ok().map(|path| FileEntry {
                path,
                size_bytes: local.size_bytes,
                sha256: local.sha256,
            })
        })
        .collect())
}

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

#[cfg(test)]
#[path = "verify_tests.rs"]
mod tests;
