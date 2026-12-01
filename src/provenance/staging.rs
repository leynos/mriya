//! Freezing a source into a private staged tree.
//!
//! Staging serves two purposes. It lets the digest describe the exact bytes a
//! remote transfer will send rather than a Git object that may differ from the
//! working tree, and it lets a ref arm exist without checking anything out over
//! the caller's working tree.
//!
//! A staged working tree is a copy, not a point-in-time snapshot: a file can
//! still change between the copy and the transfer, but the digest then
//! describes what was copied rather than a claim about later edits.

use camino::{Utf8Path, Utf8PathBuf};
use tempfile::{Builder, TempDir};

use super::{digest_tree, git::GitProbe, probe_git_identity, utf8_path};
use crate::{
    provenance::{ProvenanceError, SourceIdentity, SourceInput, TreeDigest},
    sync::{CommandRunner, SyncDestination, Syncer},
};

/// A staged source and the identity recorded for it.
#[derive(Debug)]
pub struct StagedSource {
    /// Owns the private staging directory and removes it on drop.
    _directory: TempDir,
    /// Root of the staged copy.
    root: Utf8PathBuf,
    /// The facts recorded before and after staging.
    identity: SourceIdentity,
}

impl StagedSource {
    /// Returns the staged tree's root.
    #[must_use]
    pub fn root(&self) -> &Utf8Path { &self.root }

    /// Returns the identity recorded for this source.
    #[must_use]
    pub const fn identity(&self) -> &SourceIdentity { &self.identity }

    /// Consumes the staged source, returning the identity after the staging
    /// directory has been removed.
    #[must_use]
    pub fn into_identity(self) -> SourceIdentity { self.identity }
}

/// Stages a working tree by copying it through the configured syncer.
///
/// The copy uses the same `.gitignore` filter and `.git/` exclusion as an
/// ordinary remote sync, so the staged tree contains the files a run would have
/// sent. Git identity is read from the original source, before staging, because
/// `.git` is deliberately absent from the copy.
///
/// # Errors
///
/// Returns [`ProvenanceError::MissingSource`] when `source` is absent, and
/// propagates sync or digest failures.
///
/// # Examples
///
/// ```no_run
/// use camino::Utf8Path;
/// use mriya::{
///     provenance::stage_working_tree,
///     sync::{ProcessCommandRunner, SyncConfig, Syncer},
/// };
///
/// let syncer = Syncer::new(SyncConfig::load_without_cli_args()?, ProcessCommandRunner)?;
/// let staged = stage_working_tree(Utf8Path::new("."), &syncer)?;
/// assert!(staged.identity().tree_digest.starts_with("sha256:"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn stage_working_tree<R: CommandRunner>(
    source: &Utf8Path,
    syncer: &Syncer<R>,
) -> Result<StagedSource, ProvenanceError> {
    if !source.is_dir() {
        return Err(ProvenanceError::MissingSource {
            path: source.to_path_buf(),
        });
    }

    let before = probe_git_identity(syncer.runner(), source);
    let directory = staging_directory()?;
    let root = utf8_path(directory.path())?;
    syncer.sync(source, &SyncDestination::Local { path: root.clone() })?;
    let after = probe_git_identity(syncer.runner(), source);
    if before.identity != after.identity {
        return Err(ProvenanceError::SourceChanged {
            path: source.to_path_buf(),
        });
    }

    let digest = digest_tree(&root)?;
    Ok(assemble(
        StagedTree { directory, root },
        digest,
        before,
        SourceInput::WorkingTree {
            path: source.to_string(),
        },
    ))
}

/// The directory and root of a staged tree.
pub(super) struct StagedTree {
    /// Owns the private staging directory.
    pub(super) directory: TempDir,
    /// Root of the staged copy.
    pub(super) root: Utf8PathBuf,
}

/// Joins a staged directory, its digest and its Git facts into the public
/// record.
pub(super) fn assemble(
    tree: StagedTree,
    digest: TreeDigest,
    probe: GitProbe,
    input: SourceInput,
) -> StagedSource {
    let commit = probe
        .identity
        .as_ref()
        .map(|identity| identity.commit.clone())
        .or_else(|| match &input {
            SourceInput::Ref { commit, .. } => Some(commit.clone()),
            SourceInput::WorkingTree { .. } => None,
        });
    let identity = SourceIdentity {
        arm: None,
        input,
        commit,
        tree_digest: digest.digest,
        file_count: digest.file_count,
        total_bytes: digest.total_bytes,
        pinned_inputs: digest.pinned_inputs,
        git: probe.identity,
        git_unavailable_reason: probe.unavailable_reason,
    };
    StagedSource {
        _directory: tree.directory,
        root: tree.root,
        identity,
    }
}

/// Creates a private staging directory under the system temporary directory.
pub(super) fn staging_directory() -> Result<TempDir, ProvenanceError> {
    Builder::new()
        .prefix("mriya-stage-")
        .tempdir()
        .map_err(|err| ProvenanceError::Staging {
            message: err.to_string(),
        })
}
