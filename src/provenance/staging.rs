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

use super::{GitProbe, digest_tree, utf8_path};
use crate::provenance::{ProvenanceError, SourceIdentity, SourceInput, TreeDigest};

/// The narrow transport surface staging needs.
///
/// Staging reads Git facts and copies the working tree into a private local
/// directory. Keeping those two operations behind this trait lets the
/// provenance module depend on the seam rather than the concrete transport
/// adapter.
pub trait SourceSyncer {
    /// Reads the Git identity of `source`.
    ///
    /// A source outside a repository returns a probe with an unavailable
    /// reason instead of failing.
    fn probe_git(&self, source: &Utf8Path) -> GitProbe;

    /// Copies `source` into the local staging `destination` directory.
    ///
    /// # Errors
    ///
    /// Returns the transport failure that stopped the copy.
    fn copy_tree(&self, source: &Utf8Path, destination: &Utf8Path) -> Result<(), ProvenanceError>;
}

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
/// The copy uses the same `.gitignore` filter and `.git` exclusion (matching
/// both a `.git` directory and a linked worktree's `.git` file) as an ordinary
/// remote sync, so the staged tree contains the files a run would have sent.
/// Git identity is read from the original source, before staging, because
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
pub fn stage_working_tree(
    source: &Utf8Path,
    syncer: &impl SourceSyncer,
) -> Result<StagedSource, ProvenanceError> {
    if !source.is_dir() {
        return Err(ProvenanceError::MissingSource {
            path: source.to_path_buf(),
        });
    }

    let before = syncer.probe_git(source);
    let directory = staging_directory()?;
    let root = create_staged_root(&directory)?;
    syncer.copy_tree(source, &root)?;
    let after = syncer.probe_git(source);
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

/// Name of the staged root inside the private staging directory.
const STAGED_DIRECTORY_NAME: &str = "source";

/// Creates the staging directory under the system temporary directory.
///
/// The directory's mode is tightened to the private boundary in
/// [`create_staged_root`], which runs before anything is written, so this only
/// creates an empty directory the caller immediately protects.
pub(super) fn staging_directory() -> Result<TempDir, ProvenanceError> {
    Builder::new()
        .prefix("mriya-stage-")
        .tempdir()
        .map_err(|err| ProvenanceError::Staging {
            message: err.to_string(),
        })
}

/// Creates the staged root as a child of the private staging directory.
///
/// The parent is first made owner-only through a capability handle, so the
/// boundary exists before anything is staged. Nothing is then written into the
/// parent itself: rsync archive mode applies the source root's permissions to
/// the directory it copies into, and an extraction writes into this child too,
/// so the parent keeps its `0700` mode as the privacy boundary on a shared
/// machine.
pub(super) fn create_staged_root(directory: &TempDir) -> Result<Utf8PathBuf, ProvenanceError> {
    let parent = utf8_path(directory.path())?;
    let staging = cap_std::fs_utf8::Dir::open_ambient_dir(&parent, cap_std::ambient_authority())
        .map_err(|err| ProvenanceError::Staging {
            message: format!("could not open {parent}: {err}"),
        })?;
    tighten_to_owner_only(&staging, &parent)?;
    staging
        .create_dir(STAGED_DIRECTORY_NAME)
        .map_err(|err| ProvenanceError::Staging {
            message: format!("could not create the staged root: {err}"),
        })?;
    Ok(parent.join(STAGED_DIRECTORY_NAME))
}

/// Restricts the staging directory to its owner, through a capability handle.
#[cfg(unix)]
fn tighten_to_owner_only(
    staging: &cap_std::fs_utf8::Dir,
    parent: &Utf8Path,
) -> Result<(), ProvenanceError> {
    use cap_std::fs::{Permissions, PermissionsExt as _};
    staging
        .set_permissions(".", Permissions::from_mode(0o700))
        .map_err(|err| ProvenanceError::Staging {
            message: format!("could not restrict {parent}: {err}"),
        })
}

/// Leaves the staging directory's mode as the platform created it.
#[cfg(not(unix))]
fn tighten_to_owner_only(
    _staging: &cap_std::fs_utf8::Dir,
    _parent: &Utf8Path,
) -> Result<(), ProvenanceError> {
    Ok(())
}
