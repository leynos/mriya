//! Reading a committed tree and checking the extracted bytes against it.
//!
//! `git archive` applies attribute-driven transformations such as
//! `export-ignore`, `export-subst`, `ident` and end-of-line conversion, so the
//! extracted tree is not guaranteed to equal the committed blobs. This module
//! records the committed blob identities and verifies that every committed
//! path and its content survived extraction unchanged.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, Read as _},
};

use camino::Utf8Path;
use cap_std::fs::Dir;
use sha1::Sha1;
use sha2::{Digest as _, Sha256};

use super::{
    EntryKind,
    ProvenanceError,
    ToolRunner,
    TreeEntry,
    digest::hex,
    git::REPOSITORY_ENV,
    open_dir,
    path::{decode_bytes, os_bytes, unquote_git_path},
};

/// One blob entry committed at a ref that staging must reproduce exactly.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CommittedBlob {
    /// Raw path bytes relative to the repository root.
    path: Vec<u8>,
    /// Git mode as `ls-tree` reports it, such as `100644` or `120000`.
    mode: String,
    /// Git object identifier of the committed blob.
    oid: String,
}

/// Reads the committed blob entries for `commit`, rejecting submodules.
///
/// A gitlink is the tree entry a submodule produces, and `.gitmodules` is its
/// declaration path. `git archive` writes a gitlink as an empty directory
/// without the submodule contents, so either form means the staged digest
/// could not describe what a build would see.
///
/// # Errors
///
/// Returns [`ProvenanceError::Submodules`] for a gitlink or a committed
/// `.gitmodules` path, and [`ProvenanceError::Git`] when `ls-tree` fails or
/// produces an unexpected record.
pub(super) fn read_committed_tree<R: ToolRunner>(
    runner: &R,
    repository: &Utf8Path,
    commit: &str,
) -> Result<Vec<CommittedBlob>, ProvenanceError> {
    // `core.quotePath` makes Git render every unusual byte as a C-style
    // escape, so committed names that are not UTF-8 survive as ASCII and can
    // be recovered exactly. With `-z` Git would emit the raw bytes, which the
    // captured text output has already converted lossily.
    let args = vec![
        OsString::from("-C"),
        OsString::from(repository.as_str()),
        OsString::from("-c"),
        OsString::from("core.quotePath=true"),
        OsString::from("ls-tree"),
        OsString::from("-r"),
        OsString::from("--full-tree"),
        OsString::from(commit),
    ];
    let output = runner
        .run_captured_with_env("git", &args, REPOSITORY_ENV)
        .map_err(|err| ProvenanceError::Git {
            operation: "ls-tree",
            path: repository.to_path_buf(),
            message: err.to_string(),
        })?;
    if !output.is_success() {
        return Err(ProvenanceError::Git {
            operation: "ls-tree",
            path: repository.to_path_buf(),
            message: output.stderr.trim().to_owned(),
        });
    }
    parse_ls_tree(&output.stdout, repository, commit)
}

/// Parses `ls-tree` output into committed blobs.
fn parse_ls_tree(
    stdout: &str,
    repository: &Utf8Path,
    commit: &str,
) -> Result<Vec<CommittedBlob>, ProvenanceError> {
    let mut blobs = Vec::new();
    for record in stdout.lines().filter(|line| !line.is_empty()) {
        let Some((metadata, quoted_path)) = record.split_once('\t') else {
            return Err(malformed_ls_tree(repository, record));
        };
        let mut fields = metadata.split_whitespace();
        let (Some(mode), Some(object_type), Some(oid)) =
            (fields.next(), fields.next(), fields.next())
        else {
            return Err(malformed_ls_tree(repository, record));
        };
        let path = unquote_git_path(quoted_path);
        if mode == "160000" || path == b".gitmodules" {
            return Err(ProvenanceError::Submodules {
                repository: repository.to_path_buf(),
                commit: commit.to_owned(),
            });
        }
        if object_type != "blob" || expected_kind(mode).is_none() {
            return Err(malformed_ls_tree(repository, record));
        }
        blobs.push(CommittedBlob {
            path,
            mode: mode.to_owned(),
            oid: oid.to_owned(),
        });
    }
    Ok(blobs)
}

/// Builds the error for an `ls-tree` record staging cannot interpret.
fn malformed_ls_tree(repository: &Utf8Path, record: &str) -> ProvenanceError {
    ProvenanceError::Git {
        operation: "ls-tree",
        path: repository.to_path_buf(),
        message: format!("unexpected ls-tree record: {record}"),
    }
}

/// Returns the staged entry kind a committed mode must produce.
fn expected_kind(mode: &str) -> Option<EntryKind> {
    match mode {
        "100644" | "100755" => Some(EntryKind::File),
        "120000" => Some(EntryKind::Symlink),
        _ => None,
    }
}

/// What a committed blob check found after extraction.
enum BlobState {
    /// The path is present with the committed bytes.
    Matches,
    /// The committed path is absent from the staged tree.
    Omitted,
    /// The path is present with different content or kind, optionally with
    /// why it could not be read.
    Altered(Option<String>),
}

/// The staged tree and commit a content verification compares.
#[derive(Clone, Copy)]
pub(super) struct Verification<'a> {
    /// Digested entries of the staged tree.
    pub(super) entries: &'a [TreeEntry],
    /// Blobs committed at the ref.
    pub(super) blobs: &'a [CommittedBlob],
    /// Root of the staged tree.
    pub(super) root: &'a Utf8Path,
    /// Repository the commit belongs to.
    pub(super) repository: &'a Utf8Path,
    /// Commit being materialized.
    pub(super) commit: &'a str,
}

/// Verifies that every committed path and its content survived extraction.
///
/// `git archive` applies `export-ignore`, `export-subst`, `ident` and
/// end-of-line attributes, so a committed file can be omitted or have its
/// bytes changed while retaining its path. The digest must describe the
/// commit, so an omission or substitution is refused rather than recorded.
///
/// # Errors
///
/// Returns [`ProvenanceError::Archive`] when a path was omitted or its bytes
/// differ from the committed blob, and propagates a failure to open the
/// staged root.
pub(super) fn verify_committed_contents(
    verification: Verification<'_>,
) -> Result<(), ProvenanceError> {
    // Both sides are compared as raw bytes: the digest records a non-UTF-8
    // name as hex, and the committed path has been unquoted back to bytes.
    let staged: BTreeMap<Vec<u8>, &TreeEntry> = verification
        .entries
        .iter()
        .filter(|entry| entry.kind != EntryKind::Directory)
        .filter_map(|entry| decode_bytes(&entry.path, entry.path_is_hex).map(|path| (path, entry)))
        .collect();
    let root_dir = open_dir(verification.root)?;
    let (omitted, altered) = classify_blobs(&root_dir, verification.blobs, &staged);
    if !omitted.is_empty() {
        return Err(ProvenanceError::Archive {
            repository: verification.repository.to_path_buf(),
            commit: verification.commit.to_owned(),
            message: format!(
                "committed paths were omitted during extraction (export-ignore?): {}",
                omitted.join(", ")
            ),
        });
    }
    if !altered.is_empty() {
        return Err(ProvenanceError::Archive {
            repository: verification.repository.to_path_buf(),
            commit: verification.commit.to_owned(),
            message: format!(
                concat!(
                    "committed content was altered during extraction ",
                    "(export-subst, ident or eol attribute?): {}"
                ),
                altered.join(", ")
            ),
        });
    }
    Ok(())
}

/// Classifies every committed blob as omitted, altered or matching.
fn classify_blobs(
    root_dir: &Dir,
    blobs: &[CommittedBlob],
    staged: &BTreeMap<Vec<u8>, &TreeEntry>,
) -> (Vec<String>, Vec<String>) {
    let mut omitted = Vec::new();
    let mut altered = Vec::new();
    for blob in blobs {
        let display = String::from_utf8_lossy(&blob.path).into_owned();
        match check_blob(root_dir, blob, staged.get(&blob.path).copied()) {
            BlobState::Matches => {}
            BlobState::Omitted => omitted.push(display),
            BlobState::Altered(None) => altered.push(display),
            BlobState::Altered(Some(reason)) => altered.push(format!("{display} ({reason})")),
        }
    }
    (omitted, altered)
}

/// Checks one committed blob against its staged entry.
fn check_blob(root_dir: &Dir, blob: &CommittedBlob, staged_entry: Option<&TreeEntry>) -> BlobState {
    let Some(entry) = staged_entry else {
        return BlobState::Omitted;
    };
    let Some(kind) = expected_kind(&blob.mode) else {
        return BlobState::Altered(None);
    };
    if entry.kind != kind {
        return BlobState::Altered(None);
    }
    match read_staged_entry(root_dir, &blob.path, kind) {
        Ok(content) if blob_matches(&blob.oid, &content) => BlobState::Matches,
        Ok(_) => BlobState::Altered(None),
        Err(err) => BlobState::Altered(Some(err.to_string())),
    }
}

/// Reports whether `content` hashes to the committed blob identifier.
fn blob_matches(committed_oid: &str, content: &[u8]) -> bool {
    let header = format!("blob {}\0", content.len());
    let computed = match committed_oid.len() {
        40 => {
            let mut hasher = Sha1::new();
            hasher.update(header.as_bytes());
            hasher.update(content);
            hex(&hasher.finalize())
        }
        64 => {
            let mut hasher = Sha256::new();
            hasher.update(header.as_bytes());
            hasher.update(content);
            hex(&hasher.finalize())
        }
        _ => return false,
    };
    computed == committed_oid
}

/// Reads the bytes of one staged file or symbolic link.
fn read_staged_entry(root: &Dir, path: &[u8], kind: EntryKind) -> io::Result<Vec<u8>> {
    let components: Vec<&[u8]> = path.split(|byte| *byte == b'/').collect();
    read_from_dir(root, &components, kind)
}

/// Walks `components` below `dir` and reads the final entry.
fn read_from_dir(dir: &Dir, components: &[&[u8]], kind: EntryKind) -> io::Result<Vec<u8>> {
    let Some((name_bytes, rest)) = components.split_first() else {
        return Err(invalid_entry("empty path"));
    };
    if !is_safe_component(name_bytes) {
        return Err(invalid_entry("unsafe path component"));
    }
    let name = os_component(name_bytes)?;
    if rest.is_empty() {
        return match kind {
            EntryKind::File => read_file_contents(dir, &name),
            EntryKind::Symlink => read_link_target(dir, &name),
            EntryKind::Directory | EntryKind::Other => Err(invalid_entry("unsupported entry kind")),
        };
    }
    let child = dir.open_dir(&name)?;
    read_from_dir(&child, rest, kind)
}

/// Reports whether a path component is one a committed tree may contain.
fn is_safe_component(component: &[u8]) -> bool {
    !component.is_empty() && component != b"." && component != b".."
}

/// Reads a staged regular file's bytes.
fn read_file_contents(dir: &Dir, name: &OsString) -> io::Result<Vec<u8>> {
    let mut file = dir.open(name)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Reads a staged symbolic link's target bytes, as Git stores them.
fn read_link_target(dir: &Dir, name: &OsString) -> io::Result<Vec<u8>> {
    let target = dir.read_link_contents(name)?;
    Ok(os_bytes(target.as_os_str()))
}

/// Builds an error for an entry staging cannot read safely.
fn invalid_entry(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Converts one raw path component to an operating-system string.
#[cfg(unix)]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the non-Unix sibling validates UTF-8 and returns the same Result"
)]
fn os_component(bytes: &[u8]) -> io::Result<OsString> {
    use std::os::unix::ffi::OsStringExt as _;

    Ok(OsString::from_vec(bytes.to_vec()))
}

/// Converts one raw path component to an operating-system string off Unix.
#[cfg(not(unix))]
fn os_component(bytes: &[u8]) -> io::Result<OsString> {
    std::str::from_utf8(bytes)
        .map(OsString::from)
        .map_err(|_| invalid_entry("path is not valid UTF-8"))
}
