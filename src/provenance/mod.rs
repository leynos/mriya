//! Run provenance: source identity, frozen staging, canonical digests and the
//! durable run manifest.
//!
//! A remote run cannot ask the guest for Git facts: `.git` is never transferred.
//! This module therefore records what was measured on the local side, stages the
//! exact bytes that will be sent, and describes that staged tree with a
//! canonical SHA-256 digest. Git commit and dirty state are supplementary
//! provenance; the tree digest is the fact that survives when the source is not
//! a repository at all.
//!
//! The manifest itself is written atomically: on Unix with owner-only (`0600`)
//! permissions and a directory sync, so a reader either sees a complete record
//! or the previous one; on Windows it uses default filesystem permissions and
//! sets no private ACL, so the destination directory must be owner-restricted.
//! Configuration values, secrets embedded in configuration, and command output
//! are deliberately excluded. The command vector is recorded verbatim, so a
//! secret must not be passed as a command argument.

mod cache;
mod clock;
mod digest;
mod error;
mod git;
mod manifest;
mod path;
mod ref_stage;
mod ref_tree;
mod request_record;
mod source_env;
mod staging;
mod tool;
mod walk;
mod writer;

#[cfg(test)]
mod tests;

pub use cache::{CacheRecord, CacheSettings};
use camino::Utf8Path;
pub use clock::{Clock, ClockError, SYSTEM_CLOCK, SystemClock};
pub use digest::{
    EntryKind,
    PinnedInput,
    PinnedInputKind,
    TreeDigest,
    TreeEntry,
    digest_tree,
    sha256_bytes,
};
pub use error::ProvenanceError;
pub use git::{GitIdentity, GitProbe, probe_git_identity};
pub use manifest::{
    CloudInitRecord,
    HostRecord,
    InstanceRecord,
    InvocationRecord,
    ManifestMode,
    OutcomeRecord,
    RUN_MANIFEST_SCHEMA,
    RunManifest,
    RunStatus,
    SourceIdentity,
    SourceInput,
    TeardownRecord,
};
pub use ref_stage::stage_ref;
pub use request_record::RequestRecord;
pub use source_env::SourceEnvironment;
pub use staging::{SourceSyncer, StagedSource, stage_working_tree};
pub use tool::{ToolError, ToolOutput, ToolRunner};
pub use writer::{ManifestWriter, RandomRunIds, RunIdSource, SYSTEM_RUN_IDS};

/// Converts a standard-library path to a UTF-8 path.
///
/// # Errors
///
/// Returns [`ProvenanceError::PathEncoding`] when the path is not UTF-8.
fn utf8_path(path: &std::path::Path) -> Result<camino::Utf8PathBuf, ProvenanceError> {
    camino::Utf8PathBuf::from_path_buf(path.to_path_buf()).map_err(|rejected| {
        ProvenanceError::PathEncoding {
            path: rejected.display().to_string(),
        }
    })
}

/// Opens a directory through a capability handle.
///
/// The staging and digest paths both need this, and keeping the ambient
/// authority acquisition in one place makes it obvious where the capability
/// boundary is entered.
///
/// # Errors
///
/// Returns [`ProvenanceError::Walk`] when the directory cannot be opened.
fn open_dir(path: &Utf8Path) -> Result<cap_std::fs::Dir, ProvenanceError> {
    cap_std::fs::Dir::open_ambient_dir(path, cap_std::ambient_authority()).map_err(|err| {
        ProvenanceError::Walk {
            path: path.to_string(),
            message: err.to_string(),
        }
    })
}
