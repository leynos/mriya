//! One journal file that can persist ledger snapshots.
//!
//! The store resolves where journals live; this type owns a single journal's
//! file, its owner identity, and the atomic write and removal that keep the
//! file consistent through an interruption.

use std::{fmt, io};

use camino::{Utf8Path, Utf8PathBuf};

use super::{
    JournalError,
    JournalRecord,
    ProcessIdentity,
    atomic::write_atomic,
    store::{file_name, open_parent_if_present},
};
use crate::ownership::{JournalRef, LedgerPersistError, LedgerSink, LedgerSnapshot};

/// One journal file that can persist ledger snapshots.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoveryJournal {
    /// Absolute path of the journal file.
    pub(super) path: Utf8PathBuf,
    /// Process that owns the journal.
    pub(super) owner: Option<ProcessIdentity>,
    /// Schema version the journal is written with.
    ///
    /// A journal claimed for recovery carries the migrated version so older
    /// builds keep rejecting it while this build rewrites the record.
    pub(super) version: u32,
}

impl RecoveryJournal {
    /// Returns the journal file path.
    #[must_use]
    pub fn path(&self) -> &Utf8Path { self.path.as_path() }

    /// Removes the journal file, treating absence as success.
    ///
    /// # Returns
    ///
    /// `Ok(())` when the file is gone, including when it never existed.
    ///
    /// # Errors
    ///
    /// Returns [`JournalError::Io`] when the file exists but cannot be
    /// removed.
    pub fn remove(&self) -> Result<(), JournalError> {
        let Some(dir) = open_parent_if_present(&self.path)? else {
            return Ok(());
        };
        match dir.remove_file(file_name(&self.path)?) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(JournalError::io(&self.path, &err)),
        }
    }

    /// Builds a journal handle at `path`, for error-path tests.
    #[cfg(test)]
    pub(super) const fn with_path_for_test(path: Utf8PathBuf) -> Self {
        Self {
            path,
            owner: None,
            version: super::JOURNAL_VERSION,
        }
    }

    /// Writes `contents` atomically, for error-path tests.
    #[cfg(test)]
    pub(super) fn write_contents_for_test(&self, contents: &str) -> Result<(), JournalError> {
        write_atomic(&self.path, contents)
    }

    /// Serializes `record` and replaces the journal with it atomically.
    fn write(&self, record: &JournalRecord) -> Result<(), JournalError> {
        let rendered = serde_json::to_string_pretty(record).map_err(|err| JournalError::Parse {
            path: self.path.clone(),
            message: err.to_string(),
        })?;
        write_atomic(&self.path, &rendered)
    }
}

impl LedgerSink for RecoveryJournal {
    fn persist(&self, snapshot: &LedgerSnapshot) -> Result<(), LedgerPersistError> {
        // The owner is what lets a later `mriya recover` tell a live run from
        // an abandoned journal; omitting it would make every journal look
        // abandoned.
        let mut record = JournalRecord::from_snapshot(self.version, snapshot);
        record.owner = self.owner;
        self.write(&record)
            .map_err(|err| LedgerPersistError::new(err.to_string()))
    }

    fn location(&self) -> Option<JournalRef> {
        // The path is the adapter's own identifier, handed to the domain as
        // opaque text. A journal handle always carries a path, so this yields
        // `Some`; a blank path has no reference to report.
        JournalRef::parse(self.path.as_str())
    }

    fn clear(&self) -> Result<(), LedgerPersistError> {
        self.remove()
            .map_err(|error| LedgerPersistError::new(error.to_string()))
    }
}

impl fmt::Display for RecoveryJournal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.path.as_str())
    }
}
