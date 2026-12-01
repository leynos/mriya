//! Errors raised while recording provenance.
//!
//! Each variant names the path or tool that failed, because the operator's next
//! action differs: a missing `rsync` is an installation problem, a rejected ref
//! is a typo, and an unwritable manifest path is a filesystem problem.

use camino::Utf8PathBuf;
use thiserror::Error;

use crate::sync::SyncError;

/// A provenance failure that stopped staging, digesting or writing the
/// manifest.
#[derive(Debug, Error)]
pub enum ProvenanceError {
    /// The source path does not exist or is not a directory.
    #[error("source path {path} is not a directory")]
    MissingSource {
        /// Path that was expected to be a directory.
        path: Utf8PathBuf,
    },
    /// A path could not be represented as UTF-8.
    #[error("path is not valid UTF-8: {path}")]
    PathEncoding {
        /// Lossy rendering of the rejected path.
        path: String,
    },
    /// A command could not be started.
    #[error("failed to start {program}: {message}")]
    Spawn {
        /// Program that failed to start.
        program: String,
        /// Operating-system error text.
        message: String,
    },
    /// A Git command ran but rejected its input or failed for another reason.
    #[error("git {operation} failed in {path}: {message}")]
    Git {
        /// Operation being attempted, such as `rev-parse`.
        operation: &'static str,
        /// Directory the command ran in.
        path: Utf8PathBuf,
        /// Trimmed standard error, or a description when none was produced.
        message: String,
    },
    /// A reference was rejected before any Git command saw it.
    #[error("ref {reference} is not usable: {reason}")]
    RefRejected {
        /// Reference as the user supplied it.
        reference: String,
        /// Why it was rejected.
        reason: &'static str,
    },
    /// A reference did not resolve to a commit.
    #[error("ref {reference} did not resolve to a commit in {repository}: {message}")]
    RefNotFound {
        /// Reference as the user supplied it.
        reference: String,
        /// Repository the lookup ran in.
        repository: Utf8PathBuf,
        /// Git's own explanation, trimmed.
        message: String,
    },
    /// A commit contains gitlinks (submodule entries), which this version
    /// cannot materialize faithfully.
    #[error("commit {commit} in {repository} contains gitlinks; submodule refs are not supported")]
    Submodules {
        /// Repository the commit belongs to.
        repository: Utf8PathBuf,
        /// Commit that contains the declaration.
        commit: String,
    },
    /// Creating or extracting the archive failed.
    #[error("could not materialize commit {commit} from {repository}: {message}")]
    Archive {
        /// Repository the commit belongs to.
        repository: Utf8PathBuf,
        /// Commit being materialized.
        commit: String,
        /// What failed.
        message: String,
    },
    /// The staging directory could not be created.
    #[error("could not create a staging directory: {message}")]
    Staging {
        /// Underlying failure.
        message: String,
    },
    /// Walking the staged tree failed.
    #[error("could not read {path}: {message}")]
    Walk {
        /// Path that could not be read.
        ///
        /// A tree can contain a name that is not valid UTF-8, so this is an
        /// encoded rendering rather than a filesystem path.
        path: String,
        /// Underlying failure.
        message: String,
    },
    /// The canonical entry list could not be encoded as JSON.
    #[error("could not encode the digest input: {message}")]
    Encode {
        /// Underlying serialization failure.
        message: String,
    },
    /// The manifest could not be serialized or written.
    #[error("could not write manifest {path}: {message}")]
    Manifest {
        /// Destination path.
        path: Utf8PathBuf,
        /// Underlying failure.
        message: String,
    },
    /// The source's Git identity changed while it was being staged.
    #[error("source {path} changed during staging; retry the run")]
    SourceChanged {
        /// Source path that changed.
        path: Utf8PathBuf,
    },
    /// Staging a working tree through the syncer failed.
    #[error("could not stage the working tree: {0}")]
    Sync(#[from] SyncError),
}
