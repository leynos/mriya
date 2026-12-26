//! Streaming SHA-256 verification of collected files.
//!
//! The guest produces one NUL-delimited `sha256sum --zero` listing per
//! collected path. Each received regular file is hashed locally through a
//! capability directory handle with a fixed-size read buffer, so large files
//! use bounded memory, and the two sets are compared. Symlinks are never
//! followed: `find -type f` excludes them on the guest, and the local walk
//! skips them too — including a symlink used as the collection prefix. A file
//! name that is not valid UTF-8 is reported as an explicit verification
//! failure rather than silently dropped, and names are kept as raw bytes until
//! they are rendered so two distinct non-UTF-8 names cannot collide.

use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use super::local::HASH_BUFFER_BYTES;
use super::{
    compare::{compare, display_path},
    local::collect_local,
};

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
    ///
    /// # Parameters
    /// - `reason`: why verification could not be performed.
    /// - `files`: the received files that were hashed anyway.
    ///
    /// # Returns
    /// A result with status [`VerificationStatus::Unavailable`].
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
/// # Parameters
/// - `bytes`: the raw digest listing fetched from the guest.
///
/// # Returns
/// One [`DigestEntry`] per non-empty record, in listing order.
///
/// # Errors
///
/// Returns [`VerifyError::MalformedRecord`] when a non-empty record lacks the
/// digest, separator or `./` prefix, or when a non-empty listing does not end
/// with a NUL terminator, so a truncated final record is never accepted.
pub fn parse_digest_listing(bytes: &[u8]) -> Result<Vec<DigestEntry>, VerifyError> {
    if bytes.last().is_some_and(|byte| *byte != 0) {
        // Every record before the last is NUL-terminated, so the count of
        // non-empty fragments gives the last record's zero-based index.
        let record_index = bytes
            .split(|byte| *byte == 0)
            .filter(|record| !record.is_empty())
            .count()
            .saturating_sub(1);
        return Err(malformed(
            record_index,
            "listing record is not NUL-terminated",
        ));
    }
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
/// fixed-size buffer, symlinks are skipped (a symlink used as `prefix`
/// included), and a non-UTF-8 file name on either side yields a `Mismatch`
/// result with an explicit reason.
///
/// # Parameters
/// - `destination`: the local collection destination root.
/// - `prefix`: the declared path relative to the destination root.
/// - `listing`: the raw guest digest listing.
///
/// # Returns
/// The comparison of the guest listing against the received files.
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
    let actual = collect_local(destination, prefix)?;
    Ok(compare(expected_entries, &actual))
}

/// Hashes every local regular file under `prefix` in `destination`.
///
/// Used when no guest digest listing is available, so the manifest still
/// records each received file's size and digest.
///
/// # Parameters
/// - `destination`: the local collection destination root.
/// - `prefix`: the declared path relative to the destination root.
///
/// # Returns
/// One entry per received regular file whose name is valid UTF-8.
///
/// # Errors
///
/// Returns [`VerifyError::Io`] when the destination or a file cannot be read.
pub fn list_local_files(destination: &Path, prefix: &str) -> Result<Vec<FileEntry>, VerifyError> {
    let actual = collect_local(destination, prefix)?;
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

#[cfg(test)]
#[path = "verify_tests.rs"]
mod tests;
