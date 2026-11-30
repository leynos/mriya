//! Canonical tree digests for staged sources.
//!
//! The digest must describe the bytes that will be sent, not a Git object that
//! may differ from them. The walk therefore records every entry (directories,
//! regular files and symlinks), sorts entries by raw path bytes, and hashes a
//! JSON encoding of that sorted list. Symlinks are never followed, so a link to
//! a file outside the tree cannot smuggle its target's contents into the
//! digest.

use camino::Utf8Path;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::{ProvenanceError, open_dir};

/// Names treated as the project's dependency lockfile inputs.
const LOCKFILE_NAMES: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "go.sum",
    "poetry.lock",
    "uv.lock",
    "Pipfile.lock",
    "Gemfile.lock",
    "composer.lock",
];

/// Names treated as the project's toolchain pin inputs.
const TOOLCHAIN_NAMES: &[&str] = &[
    "rust-toolchain.toml",
    "rust-toolchain",
    ".tool-versions",
    ".nvmrc",
    ".python-version",
    "mise.toml",
];

/// What kind of filesystem entry a digest entry describes.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EntryKind {
    /// A regular file.
    File,
    /// A directory.
    Directory,
    /// A symbolic link, recorded by target rather than by content.
    Symlink,
    /// A device, socket, FIFO or other special entry.
    Other,
}

/// One entry in the canonical tree description.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TreeEntry {
    /// Path relative to the staged root, with `/` separators.
    pub path: String,
    /// What the entry is.
    pub kind: EntryKind,
    /// Unix permission bits, or `0` on a platform that does not expose them.
    pub mode: u32,
    /// Size in bytes: file length, target length, or `0` for a directory.
    pub size: u64,
    /// SHA-256 of a regular file's contents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Target of a symbolic link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

/// Whether a pinned input is a lockfile or a toolchain description.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PinnedInputKind {
    /// A dependency lockfile such as `Cargo.lock`.
    Lockfile,
    /// A toolchain description such as `rust-toolchain.toml`.
    Toolchain,
}

/// A top-level file that pins part of the build environment.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinnedInput {
    /// Which class of pin this file provides.
    pub kind: PinnedInputKind,
    /// File name at the root of the staged tree.
    pub path: String,
    /// SHA-256 of the file's contents.
    pub sha256: String,
    /// File length in bytes.
    pub size_bytes: u64,
}

/// The canonical digest of one staged tree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TreeDigest {
    /// `sha256:<hex>` over the canonical entry list.
    pub digest: String,
    /// Sorted entries the digest covers.
    pub entries: Vec<TreeEntry>,
    /// Number of regular files.
    pub file_count: u64,
    /// Total bytes held by regular files.
    pub total_bytes: u64,
    /// Present lockfile and toolchain pins.
    pub pinned_inputs: Vec<PinnedInput>,
}

/// Walks `root` and returns its canonical digest.
///
/// The walk never follows a symlink, sorts entries by raw path bytes, and
/// records permission bits and file hashes. An empty directory therefore has a
/// stable digest of its own rather than sharing the digest of an absent tree.
///
/// # Errors
///
/// Returns [`ProvenanceError::Walk`] when the tree cannot be read or a path is
/// not UTF-8, and [`ProvenanceError::Encode`] when the entry list cannot be
/// serialized.
///
/// # Examples
///
/// ```no_run
/// use camino::Utf8Path;
/// use mriya::provenance::digest_tree;
///
/// let digest = digest_tree(Utf8Path::new("/tmp/staged"))?;
/// assert!(digest.digest.starts_with("sha256:"));
/// # Ok::<(), mriya::provenance::ProvenanceError>(())
/// ```
pub fn digest_tree(root: &Utf8Path) -> Result<TreeDigest, ProvenanceError> {
    let dir = open_dir(root)?;
    let mut entries = Vec::new();
    super::walk::walk(&dir, "", &mut entries)?;
    entries.sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes()));

    let root_metadata = dir
        .symlink_metadata(".")
        .map_err(|err| ProvenanceError::Walk {
            path: root.to_path_buf(),
            message: err.to_string(),
        })?;
    let root_mode = super::walk::permission_bits(&root_metadata);
    let canonical = serde_json::to_vec(&serde_json::json!({
        "root_mode": root_mode,
        "entries": entries,
    }))
    .map_err(|err| ProvenanceError::Encode {
        message: err.to_string(),
    })?;
    let digest = format!("sha256:{}", hex(&Sha256::digest(&canonical)));

    let file_count = entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::File)
        .count();
    let total_bytes = entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::File)
        .fold(0_u64, |total, entry| total.saturating_add(entry.size));

    Ok(TreeDigest {
        digest,
        pinned_inputs: pinned_inputs(&entries),
        file_count: u64::try_from(file_count).unwrap_or(u64::MAX),
        total_bytes,
        entries,
    })
}

/// Finds the lockfile and toolchain pins present at the tree root.
fn pinned_inputs(entries: &[TreeEntry]) -> Vec<PinnedInput> {
    let mut pins = Vec::new();
    collect_pins(
        entries,
        LOCKFILE_NAMES,
        PinnedInputKind::Lockfile,
        &mut pins,
    );
    collect_pins(
        entries,
        TOOLCHAIN_NAMES,
        PinnedInputKind::Toolchain,
        &mut pins,
    );
    pins
}

/// Appends one pin per present name in `names`.
fn collect_pins(
    entries: &[TreeEntry],
    names: &[&str],
    kind: PinnedInputKind,
    pins: &mut Vec<PinnedInput>,
) {
    for name in names {
        let Some(entry) = entries.iter().find(|entry| {
            entry.path == *name && entry.kind == EntryKind::File && entry.sha256.is_some()
        }) else {
            continue;
        };
        let Some(digest) = entry.sha256.as_ref() else {
            continue;
        };
        pins.push(PinnedInput {
            kind,
            path: (*name).to_owned(),
            sha256: digest.clone(),
            size_bytes: entry.size,
        });
    }
}

/// Returns the SHA-256 digest of `bytes` in the same `sha256:<hex>` form the
/// tree digest uses.
///
/// # Examples
///
/// ```
/// use mriya::provenance::sha256_bytes;
///
/// assert_eq!(
///     sha256_bytes(b""),
///     "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
/// );
/// ```
#[must_use]
pub fn sha256_bytes(bytes: &[u8]) -> String { format!("sha256:{}", hex(&Sha256::digest(bytes))) }

/// Renders bytes as lower-case hexadecimal.
pub(super) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut rendered = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        write!(rendered, "{byte:02x}").ok();
    }
    rendered
}
