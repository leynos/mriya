//! Durable storage for recovery journals.
//!
//! Journals are replaced atomically through a same-directory temporary file so
//! an interrupted write leaves either the previous snapshot or the new one,
//! never a partial file.

use std::{
    io::{self, Write},
    sync::Arc,
};

use camino::{Utf8Path, Utf8PathBuf};
#[cfg(unix)]
use cap_std::fs_utf8::OpenOptionsExt as _;
use cap_std::{
    ambient_authority,
    fs_utf8::{Dir, OpenOptions},
};

use super::{
    APP_DIR,
    HOME_ENV,
    IdentityReadError,
    IdentitySource,
    JOURNAL_EXTENSION,
    JOURNAL_VERSION,
    JournalError,
    JournalRecord,
    ProcessIdentity,
    RUNS_DIR,
    STATE_DIR_ENV,
    XDG_STATE_HOME_ENV,
    journal_file::RecoveryJournal,
};
use crate::ownership::{AllocationTag, LedgerSink};

/// Directory that holds recovery journals.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JournalStore {
    /// Absolute path to the journal directory.
    root: Utf8PathBuf,
}

impl JournalStore {
    /// Resolves the journal directory from the injected environment.
    ///
    /// The base directory is `MRIYA_STATE_DIR`, then `XDG_STATE_HOME`, then
    /// `$HOME/.local/state`; journals live in `mriya/runs` beneath it.
    ///
    /// # Errors
    ///
    /// Returns [`JournalError::NoStateDir`] when none of the three variables
    /// yields a non-blank directory.
    pub fn from_env(env: &impl mockable::Env) -> Result<Self, JournalError> {
        let base = if let Some(base) = first_non_blank(env, &[STATE_DIR_ENV, XDG_STATE_HOME_ENV])? {
            base
        } else {
            let home = first_non_blank(env, &[HOME_ENV])?.ok_or(JournalError::NoStateDir)?;
            format!("{home}/.local/state")
        };
        Ok(Self::at_root(
            Utf8PathBuf::from(base).join(APP_DIR).join(RUNS_DIR),
        ))
    }

    /// Uses `root` as the journal directory.
    #[must_use]
    pub const fn at_root(root: Utf8PathBuf) -> Self { Self { root } }

    /// Returns the journal directory.
    #[must_use]
    pub fn root(&self) -> &Utf8Path { self.root.as_path() }

    /// Reports whether `tag` names a journal file verbatim.
    ///
    /// A journal file must stay inside the state directory. The ownership tag
    /// type is provider-neutral and accepts any non-empty suffix, so the rule
    /// that makes a suffix safe as one filename component lives here in the
    /// adapter: the suffix must not contain a path separator, must not name
    /// the parent directory, and must not contain `%`.
    ///
    /// `%` is unsafe because [`JournalStore::journal_path`] percent-encodes an
    /// unsafe tag. A literal `%` left verbatim would let the tag
    /// `mriya-alloc-a%2Fb` share the name of the encoded tag `mriya-alloc-a/b`,
    /// so two distinct allocations could overwrite each other's journal. With
    /// `%` unsafe, every encoded name contains a `%` and no verbatim name does,
    /// which keeps the two sets of names disjoint.
    ///
    /// # Returns
    ///
    /// `true` when `tag` can be used as a filename unchanged.
    #[must_use]
    pub fn is_safe_journal_name(tag: &AllocationTag) -> bool {
        let suffix = tag.suffix();
        !suffix.is_empty() && suffix != ".." && !suffix.contains(['/', '\\', '%'])
    }

    /// Returns the journal path for `tag`.
    ///
    /// A tag that is not safe as a filename is percent-encoded rather than
    /// written verbatim, so a journal can never be placed outside `root` and
    /// no two distinct tags share a name. Recovery reads the allocation tag
    /// from the journal's contents, so the encoded name costs nothing on
    /// replay. Tags produced by [`AllocationTag::generate`] are always safe and
    /// keep their exact name. An empty suffix is encoded too, which keeps the
    /// name non-empty; a `%` is always encoded, so a literal `%XX` in a tag can
    /// never be mistaken for the encoding of a path separator.
    #[must_use]
    pub fn journal_path(&self, tag: &AllocationTag) -> Utf8PathBuf {
        let stem = if Self::is_safe_journal_name(tag) {
            tag.to_string()
        } else {
            // Encode the whole tag so the prefix stays readable and every
            // unsafe byte in it becomes `%XX`.
            percent_encode(tag.as_str())
        };
        self.root.join(format!("{stem}.{JOURNAL_EXTENSION}"))
    }

    /// Builds the journal handle for `tag` without writing anything yet.
    ///
    /// The owner is read through `identity`, so the caller decides whether the
    /// record describes the current process or a fixed test identity.
    /// # Errors
    ///
    /// Returns [`JournalError::Identity`] when the current process entry
    /// exists but cannot be read; a host without `/proc` records no owner.
    pub fn handle(
        &self,
        tag: &AllocationTag,
        identity: &dyn IdentitySource,
    ) -> Result<RecoveryJournal, JournalError> {
        let owner = read_owner(identity)?;
        Ok(RecoveryJournal {
            path: self.journal_path(tag),
            owner,
        })
    }

    /// Lists every journal file, sorted, treating a missing directory as none.
    ///
    /// # Errors
    ///
    /// Returns [`JournalError::Io`] when the directory exists but cannot be
    /// read.
    pub fn journals(&self) -> Result<Vec<Utf8PathBuf>, JournalError> {
        let entries = match Dir::open_ambient_dir(&self.root, ambient_authority()) {
            Ok(dir) => dir,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(JournalError::io(&self.root, &err)),
        };

        let mut paths = Vec::new();
        for entry_result in entries
            .read_dir(".")
            .map_err(|err| JournalError::io(&self.root, &err))?
        {
            let dir_entry = entry_result.map_err(|err| JournalError::io(&self.root, &err))?;
            let file_type = dir_entry
                .file_type()
                .map_err(|err| JournalError::io(&self.root, &err))?;
            if !file_type.is_file() {
                continue;
            }
            let name = dir_entry
                .file_name()
                .map_err(|err| JournalError::io(&self.root, &err))?;
            if name.ends_with(&format!(".{JOURNAL_EXTENSION}")) {
                paths.push(self.root.join(name));
            }
        }
        paths.sort();
        Ok(paths)
    }

    /// Reads and validates the journal at `path`.
    ///
    /// # Errors
    ///
    /// Returns [`JournalError::Io`] when the file cannot be read and
    /// [`JournalError::Parse`] when it is not a supported journal.
    pub fn load(&self, path: &Utf8Path) -> Result<JournalRecord, JournalError> {
        let dir = open_parent(path)?;
        let file_name = file_name(path)?;
        let contents = dir
            .read_to_string(file_name)
            .map_err(|err| JournalError::io(path, &err))?;
        let record: JournalRecord =
            serde_json::from_str(&contents).map_err(|err| JournalError::Parse {
                path: path.to_path_buf(),
                message: err.to_string(),
            })?;
        if record.version != JOURNAL_VERSION {
            return Err(JournalError::Parse {
                path: path.to_path_buf(),
                message: format!(
                    "unsupported journal version {}; expected {JOURNAL_VERSION}",
                    record.version
                ),
            });
        }
        Ok(record)
    }

    /// Reads `path` and returns the record together with its journal handle.
    ///
    /// Unlike [`JournalStore::handle`], opening a journal reads an existing
    /// file; it does not claim the journal, so two processes can still race to
    /// replay it.
    ///
    /// # Parameters
    ///
    /// - `path`: journal file to read.
    /// - `identity`: source of the owner recorded by later writes through the returned sink.
    ///
    /// # Returns
    ///
    /// The parsed record and a sink that writes later snapshots back to the
    /// same file.
    ///
    /// # Errors
    ///
    /// Returns the same failures as [`JournalStore::load`].
    pub fn open(
        &self,
        path: &Utf8Path,
        identity: &dyn IdentitySource,
    ) -> Result<(JournalRecord, Arc<dyn LedgerSink>), JournalError> {
        let record = self.load(path)?;
        let owner = read_owner(identity)?;
        let journal: Arc<dyn LedgerSink> = Arc::new(RecoveryJournal {
            path: path.to_path_buf(),
            owner,
        });
        Ok((record, journal))
    }

    /// Removes `path`, treating an already-absent journal as success.
    ///
    /// A missing parent directory means the journal is already gone, so it is
    /// success too; permission and other I/O failures are still reported.
    ///
    /// # Parameters
    ///
    /// - `path`: journal file to remove.
    ///
    /// # Errors
    ///
    /// Returns [`JournalError::Io`] when the file exists but cannot be
    /// removed.
    pub fn remove(&self, path: &Utf8Path) -> Result<(), JournalError> {
        let Some(dir) = open_parent_if_present(path)? else {
            return Ok(());
        };
        match dir.remove_file(file_name(path)?) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(JournalError::io(path, &err)),
        }
    }
}

/// Reads the writer's owner, keeping an unsupported platform ownerless.
///
/// A host without `/proc` cannot identify any process and records no owner;
/// an entry that exists but cannot be read or parsed remains an error so a
/// real ownership problem is never hidden as ownerless.
fn read_owner(identity: &dyn IdentitySource) -> Result<Option<ProcessIdentity>, JournalError> {
    match identity.current() {
        Ok(owner) => Ok(Some(owner)),
        Err(IdentityReadError::ProcUnavailable { .. }) => Ok(None),
        Err(error) => Err(JournalError::Identity(error)),
    }
}

/// Percent-encodes every byte outside the unreserved filename set.
///
/// Only RFC 3986 unreserved characters (`A-Z`, `a-z`, `0-9`, `-`, `.`, `_`,
/// and `~`) pass through unchanged. A path separator, a backslash, a
/// whitespace character, and any other byte therefore become `%XX`, so the
/// result is always one safe filename component. Because `/` is always
/// encoded, an encoded name can never encode to the literal text `..`.
fn percent_encode(value: &str) -> String {
    use std::fmt::Write as _;

    value.bytes().fold(String::new(), |mut encoded, byte| {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            // Writing into a `String` cannot fail.
            let _written = write!(encoded, "%{byte:02X}");
        }
        encoded
    })
}

/// Opens the directory that contains `path`.
fn open_parent(path: &Utf8Path) -> Result<Dir, JournalError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_str().is_empty())
        .unwrap_or_else(|| Utf8Path::new("."));
    Dir::open_ambient_dir(parent, ambient_authority()).map_err(|err| JournalError::io(parent, &err))
}

/// Opens the directory that contains `path`, reporting `None` when it is
/// absent.
///
/// A removal against a directory that does not exist has already reached its
/// postcondition: the journal is not there.
pub(super) fn open_parent_if_present(path: &Utf8Path) -> Result<Option<Dir>, JournalError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_str().is_empty())
        .unwrap_or_else(|| Utf8Path::new("."));
    match Dir::open_ambient_dir(parent, ambient_authority()) {
        Ok(dir) => Ok(Some(dir)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(JournalError::io(parent, &err)),
    }
}

/// Returns the file name of `path`.
pub(super) fn file_name(path: &Utf8Path) -> Result<&str, JournalError> {
    path.file_name().ok_or_else(|| JournalError::Io {
        path: path.to_path_buf(),
        message: String::from("journal path has no file name"),
    })
}

/// Writes `contents` to a same-directory temporary file, then renames it over
/// `path`.
///
/// The temporary file is created with mode `0600` so the journal, which names
/// billable resources, is never readable by other users, even briefly.
pub(super) fn write_atomic(path: &Utf8Path, contents: &str) -> Result<(), JournalError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_str().is_empty())
        .unwrap_or_else(|| Utf8Path::new("."));
    let name = file_name(path)?;

    Dir::create_ambient_dir_all(parent, ambient_authority())
        .map_err(|err| JournalError::io(parent, &err))?;
    let dir = Dir::open_ambient_dir(parent, ambient_authority())
        .map_err(|err| JournalError::io(parent, &err))?;

    // A fresh staging name per write: a stale file from an interrupted write
    // may be group- or world-readable, and reopening it would keep that mode
    // while the journal contents are written.
    let temporary = format!(".{name}.{staging}.tmp", staging = uuid::Uuid::new_v4());
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);

    let mut file = dir
        .open_with(&temporary, &options)
        .map_err(|err| JournalError::io(path, &err))?;
    file.write_all(contents.as_bytes())
        .map_err(|err| JournalError::io(path, &err))?;
    file.sync_all()
        .map_err(|err| JournalError::io(path, &err))?;
    drop(file);

    dir.rename(&temporary, &dir, name)
        .map_err(|err| JournalError::io(path, &err))?;
    // The rename is only durable once the directory entry is on disk; a
    // crash could otherwise restore an older snapshot after the write was
    // acknowledged.
    dir.open(".")
        .and_then(|handle| handle.sync_all())
        .map_err(|err| JournalError::io(parent, &err))
}

/// Returns the first variable among `names` that holds a non-blank value.
///
/// Only the blank check trims; the returned value keeps its original bytes, so
/// a state directory whose name ends in a space still selects that directory.
/// A value that is not valid UTF-8 is an error rather than a reason to search
/// a different directory.
fn first_non_blank(
    env: &impl mockable::Env,
    names: &[&'static str],
) -> Result<Option<String>, JournalError> {
    for name in names {
        match env.raw(name) {
            Ok(value) if value.trim().is_empty() => {}
            Ok(value) => return Ok(Some(value)),
            Err(std::env::VarError::NotPresent) => {}
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(JournalError::UndecodableStateDir { name });
            }
        }
    }
    Ok(None)
}
