//! Durable recovery journals for ownership ledgers.
//!
//! Each allocation owns one JSON journal under the state directory. The
//! journal is written before the first provider request and rewritten after
//! every allocation, using a same-directory temporary file and an atomic
//! rename, so an interrupted process leaves either the previous complete
//! snapshot or the new one. `mriya recover` replays the journals that remain.

use std::{io, sync::Arc};

use camino::{Utf8Path, Utf8PathBuf};
use thiserror::Error;

use crate::ownership::{LedgerPersistError, LedgerSink, ResourceLedger};

/// Environment variable that overrides the base state directory.
pub const STATE_DIR_ENV: &str = "MRIYA_STATE_DIR";
/// Environment variable that overrides the XDG state home.
const XDG_STATE_HOME_ENV: &str = "XDG_STATE_HOME";
/// Environment variable naming the home directory used when XDG is unset.
const HOME_ENV: &str = "HOME";
/// Application directory created beneath the state base directory.
const APP_DIR: &str = "mriya";
/// Directory that holds one journal per allocation.
const RUNS_DIR: &str = "runs";
/// Journal schema version written by this build.
const JOURNAL_VERSION: u32 = 1;
/// Journal schema version claimed by a new-format recovery.
///
/// Older recovery builds reject any version other than [`JOURNAL_VERSION`], so
/// a journal a new recovery has claimed is marked with this version before its
/// claim is granted. The record is written inside a migration barrier
/// directory at the logical journal path, so an older recovery that had
/// already loaded the version-1 record cannot rewrite the path, and an older
/// recovery that starts after the migration fence is removed cannot list or
/// load the barrier. New builds accept both versions and preserve the claimed
/// version when they rewrite the journal during replay.
const MIGRATED_JOURNAL_VERSION: u32 = 2;

/// Reports whether `version` names a journal schema this build can read.
const fn is_supported_journal_version(version: u32) -> bool {
    matches!(version, JOURNAL_VERSION | MIGRATED_JOURNAL_VERSION)
}
/// File extension used for journals, which also filters temporary files out of
/// listings.
const JOURNAL_EXTENSION: &str = "json";

/// Errors raised while reading or writing recovery journals.
#[derive(Debug, Error)]
pub enum JournalError {
    /// Raised when neither the state override nor a home directory is set.
    #[error("cannot determine the state directory: set MRIYA_STATE_DIR, XDG_STATE_HOME, or HOME")]
    NoStateDir,
    /// Raised when a state-directory setting cannot be decoded as UTF-8.
    #[error("state directory setting {name} is not valid UTF-8")]
    UndecodableStateDir {
        /// Name of the offending environment variable.
        name: &'static str,
    },
    /// Raised when a journal path cannot be read or written.
    #[error("failed to access {path}: {message}")]
    Io {
        /// Path that failed.
        path: Utf8PathBuf,
        /// Human-readable failure description.
        message: String,
    },
    /// Raised when the migration fence at the legacy claim path is missing
    /// while a current claim is held.
    ///
    /// An older reclaimer that paused before the fence was published can
    /// rename it away, letting another older claimant publish a legacy claim
    /// beside the current one. Replay refuses to continue until the operator
    /// confirms no other recovery is running.
    #[error(
        "the migration fence {path} is missing while a current claim is held; \
         ensure no recovery is running and retry"
    )]
    MissingLegacyFence {
        /// Path where the migration fence was expected.
        path: Utf8PathBuf,
    },
    /// Raised when a legacy claim or migration-boundary file excludes this
    /// build.
    ///
    /// An older reclaimer can have read an exited-owner claim and paused before
    /// replacing it, so this build refuses every non-fence file at the legacy
    /// path and every ownerless `.claim` until the operator confirms no older
    /// or current recovery is running and removes the named file.
    #[error(
        "claim {path} is a legacy or unfenced claim that cannot be safely taken over; \
         ensure no recovery is running, remove that claim file, and retry"
    )]
    UnfencedLegacyClaim {
        /// Path of the claim file that cannot be proven abandoned.
        path: Utf8PathBuf,
    },
    /// Raised when a claim body is empty, malformed, or unreadable.
    ///
    /// The body may be a writer, including an older build that does not hold
    /// the claim lock, that has not finished writing its owner, or a file the
    /// reader could not inspect. Age cannot prove the holder gone, so this
    /// build refuses to reclaim the claim until the operator confirms no
    /// recovery is running and removes it.
    #[error(
        "claim {path} has an empty, malformed, or unreadable body, so it cannot be proven \
         abandoned; ensure no recovery is running, remove that claim file, and retry"
    )]
    MalformedClaim {
        /// Path of the claim file that cannot be proven abandoned.
        path: Utf8PathBuf,
    },
    /// Raised when the current process identity cannot be read.
    #[error("could not read the current process identity: {0}")]
    Identity(#[from] IdentityReadError),
    /// Raised when a journal is not valid JSON or has an unsupported schema.
    #[error("failed to parse journal {path}: {message}")]
    Parse {
        /// Path that failed to parse.
        path: Utf8PathBuf,
        /// Human-readable failure description.
        message: String,
    },
}

impl JournalError {
    /// Builds an I/O failure naming `path`.
    fn io(path: &Utf8Path, err: &io::Error) -> Self {
        Self::Io {
            path: path.to_path_buf(),
            message: err.to_string(),
        }
    }
}

impl JournalRecord {
    /// Builds a ledger that persists through `journal`, preloaded with this
    /// record's entries.
    ///
    /// The name states the durable write: restoring writes the snapshot back
    /// through `journal`, so a later allocation change cannot act on a
    /// journal the process has only read.
    ///
    /// # Parameters
    ///
    /// - `journal`: durable sink that every later ledger change is written to.
    ///
    /// # Returns
    ///
    /// A ledger carrying this record's tag, scope, entries, unknown-outcome
    /// flag, and in-flight markers, so replaying cleanup acts on exactly what
    /// the journal recorded.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerPersistError`] when the restored snapshot cannot be
    /// written back through `journal`. Recovery must then keep the journal and
    /// report that it could not be replayed rather than clean up from memory
    /// alone.
    pub fn restore_ledger(
        self,
        journal: Arc<dyn LedgerSink>,
    ) -> Result<ResourceLedger, LedgerPersistError> {
        let restored = self.into_snapshot();
        let tag = restored.allocation.clone();
        let scope = restored.scope.clone();
        let ledger = ResourceLedger::with_tag(scope, tag, Some(journal));
        ledger.restore_snapshot(restored)?;
        Ok(ledger)
    }
}

/// Atomic journal replacement.
mod atomic;
/// Exclusive claims that serialize replay.
mod claim;
/// Process that owns a journal.
mod identity;
/// The on-disk journal schema and its domain translation.
mod journal_dto;
/// Reading, writing, and removing journal files.
mod journal_file;
/// Migration barrier layout for journals loaded by an older build.
mod layout;
/// Discovery and repair of interrupted migration-barrier publication.
mod migration;
mod report;
mod store;

pub use claim::JournalClaim;
pub use identity::{AmbientIdentity, IdentityReadError, IdentitySource, Liveness, ProcessIdentity};
pub use journal_dto::{
    JournalAllocationTag,
    JournalDisposition,
    JournalEntry,
    JournalPendingCreate,
    JournalRecord,
    JournalResourceKind,
    JournalResourceRef,
    JournalScope,
    JournalStorageFamily,
    JournalUnaccountedAddress,
};
pub use journal_file::RecoveryJournal;
pub use report::{
    KeptReason,
    OverrideConflict,
    PendingJournals,
    PromotionWarning,
    RecoveryEvent,
    RecoveryReport,
    ReplayStep,
    ResolutionFailure,
    Settlement,
};
pub use store::JournalStore;

#[cfg(test)]
mod tests;
