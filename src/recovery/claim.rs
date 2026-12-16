//! Exclusive claims on recovery journals.
//!
//! A claim is a lock file created beside the journal. Holding it across the
//! owner check and the replay is what stops two `mriya recover` processes from
//! replaying the same journal at once.
//!
//! Creating or taking over a claim is itself serialized: every claimant holds
//! an OS advisory lock on one stable `.claims.lock` file in the journal
//! directory for the whole check-and-create step. Without that, a reclaimer
//! that read an abandoned claim could rename or remove a *replacement* created
//! by another process in the meantime, and a third process would then create a
//! second claim while the first was still replaying.
//!
//! A recorded owner is taken over only when it provably exited. An empty or
//! unparsable body is not proof: it may be a claimant that has created the
//! file but not yet written its owner. Such a body is reclaimed only once the
//! file's modification time is older than [`MALFORMED_CLAIM_GRACE`], so a
//! permanently malformed claim left by a crash does not block recovery for
//! ever while a live writer is still given its whole write window.

use std::{
    io::{self, Write},
    time::{Duration, SystemTime},
};

use camino::{Utf8Path, Utf8PathBuf};
#[cfg(unix)]
use cap_std::fs_utf8::OpenOptionsExt as _;
use cap_std::{
    ambient_authority,
    fs_utf8::{Dir, File, OpenOptions},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    IdentitySource,
    JournalError,
    JournalStore,
    Liveness,
    ProcessIdentity,
    store::{file_name, open_parent_if_present},
};

/// Stable file whose advisory lock serializes claim creation and takeover.
///
/// The file is never removed: unlinking a locked file would let another
/// process create a different inode and serialize against nobody.
const CLAIM_SERIALIZATION_FILE: &str = ".claims.lock";

/// How old an unparsable claim file must be before a reclaimer may take it.
///
/// Sixty seconds is far longer than the create-then-write window a claimant
/// needs, so a body this old was abandoned by a crashed writer rather than
/// caught mid-write, yet a stale claim still becomes reclaimable without an
/// operator's help.
pub(crate) const MALFORMED_CLAIM_GRACE: Duration = Duration::from_secs(60);

impl JournalStore {
    /// Claims `path` for replay, or reports that another process holds it.
    ///
    /// The claim is a lock file created exclusively beside the journal. It is
    /// what makes the owner check and the replay atomic: without it two
    /// `mriya recover` processes could both read an abandoned owner and then
    /// replay the same journal, with the second acting on resources the first
    /// already deleted.
    ///
    /// # Parameters
    ///
    /// - `path`: journal file to claim.
    ///
    /// # Returns
    ///
    /// `Some(claim)` when this process owns the journal until the claim is
    /// dropped, or `None` when another process holds it or is taking it over.
    ///
    /// # Errors
    ///
    /// Returns [`JournalError::Io`] when the claim file cannot be created for
    /// a reason other than an existing claim, or when the serialization lock
    /// cannot be taken.
    pub fn claim(
        &self,
        path: &Utf8Path,
        identity: &dyn IdentitySource,
    ) -> Result<Option<JournalClaim>, JournalError> {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_str().is_empty())
            .unwrap_or_else(|| Utf8Path::new("."));
        let name = file_name(path)?;
        let lock_name = format!(".{name}.lock");
        Dir::create_ambient_dir_all(parent, ambient_authority())
            .map_err(|err| JournalError::io(parent, &err))?;
        let dir = Dir::open_ambient_dir(parent, ambient_authority())
            .map_err(|err| JournalError::io(parent, &err))?;
        let lock_path = parent.join(&lock_name);
        // Held for the whole create-or-take-over step, so no other claimant can
        // interleave between reading a claim's body and acting on it.
        let _serialization = ClaimSerialization::acquire(&dir, parent)?;
        match create_claim(&dir, &lock_name, &lock_path, identity) {
            Ok(token) => Ok(confirmed_claim(&dir, &lock_name, &lock_path, &token)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                Self::reclaim_abandoned(&dir, &lock_name, &lock_path, identity)
            }
            Err(error) => Err(JournalError::io(&lock_path, &error)),
        }
    }

    /// Takes over a claim whose recorded owner provably exited.
    ///
    /// The caller holds the serialization lock, so no other claimant can
    /// create a replacement between the check and the removal. The stale file
    /// is removed and a new claim created in its place; the new claim is then
    /// verified against the token this process wrote, so a claimant that loses
    /// the file after creating it does not believe it holds the journal.
    ///
    /// A holder whose owner was not recorded, whose liveness cannot be read,
    /// or whose body is empty or malformed might still be running, so it is
    /// left alone. The single exception is a malformed body older than
    /// [`MALFORMED_CLAIM_GRACE`], which can only have been left by a writer
    /// that died without finishing.
    fn reclaim_abandoned(
        dir: &Dir,
        lock_name: &str,
        lock_path: &Utf8Path,
        identity: &dyn IdentitySource,
    ) -> Result<Option<JournalClaim>, JournalError> {
        if !claim_is_reclaimable(dir, lock_name) {
            return Ok(None);
        }
        match dir.remove_file(lock_name) {
            Ok(()) => {}
            // The file disappeared while this process held the serialization
            // lock, which only the guard's own drop can do; the claim is gone,
            // so there is nothing to take over.
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(JournalError::io(lock_path, &error)),
        }
        create_claim_or_none(dir, lock_name, lock_path, identity)
    }
}

/// Reports whether a claim's recorded holder provably exited.
///
/// An owner that is alive or unidentified does not prove an exit, and neither
/// does a body that is absent, unreadable, or unparsable. A malformed body is
/// reclaimable only once it is older than [`MALFORMED_CLAIM_GRACE`], because a
/// claimant writes its owner immediately after creating the file.
fn claim_is_reclaimable(dir: &Dir, lock_name: &str) -> bool {
    match read_claim_body(dir, lock_name) {
        ClaimBody::Owner(claim) => claim
            .owner
            .is_some_and(|recorded| recorded.liveness() == Liveness::Exited),
        ClaimBody::Malformed => stale_beyond_grace(dir, lock_name),
        ClaimBody::Missing => false,
    }
}

/// Reports whether the claim file's modification time is older than the grace
/// period.
///
/// An unreadable metadata entry or a modification time in the future is not
/// stale: the reclaimer cannot prove when the body was written.
fn stale_beyond_grace(dir: &Dir, name: &str) -> bool {
    // `cap_std` reports time with its own type; convert it so the age is
    // compared against the standard clock rather than a second time type.
    let modified = dir
        .metadata(name)
        .and_then(|metadata| metadata.modified())
        .map(cap_std::time::SystemTime::into_std);
    modified.is_ok_and(|written| {
        SystemTime::now()
            .duration_since(written)
            .is_ok_and(|age| age >= MALFORMED_CLAIM_GRACE)
    })
}

/// Serializes claim creation and takeover across processes.
///
/// The guard releases the OS advisory lock when it drops, and the kernel
/// releases it when the process dies, so a crashed claimant never blocks a
/// later takeover.
#[derive(Debug)]
struct ClaimSerialization {
    /// Handle the advisory lock is held on.
    _file: File,
}

impl ClaimSerialization {
    /// Takes the advisory lock for `parent`, blocking until it is free.
    fn acquire(dir: &Dir, parent: &Utf8Path) -> Result<Self, JournalError> {
        let path = parent.join(CLAIM_SERIALIZATION_FILE);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        options.mode(0o600);
        let file = dir
            .open_with(CLAIM_SERIALIZATION_FILE, &options)
            .map_err(|error| JournalError::io(&path, &error))?;
        lock_exclusively(&file, &path)?;
        Ok(Self { _file: file })
    }
}

/// Takes the exclusive platform lock on `file`.
#[cfg(unix)]
fn lock_exclusively(file: &File, path: &Utf8Path) -> Result<(), JournalError> {
    rustix::fs::flock(file, rustix::fs::FlockOperation::LockExclusive)
        .map_err(|error| JournalError::io(path, &io::Error::from(error)))
}

/// Takes the exclusive platform lock on `file` for Windows.
///
/// The standard library's exclusive lock is `LockFileEx` on Windows. Only a
/// clone is converted, so the capability handle the guard keeps still owns the
/// file and the converted handle is dropped at the end of this call.
#[cfg(windows)]
fn lock_exclusively(file: &File, path: &Utf8Path) -> Result<(), JournalError> {
    file.try_clone()
        .and_then(|clone| Ok(clone.into_std()))
        .and_then(|owned| owned.lock())
        .map_err(|error| JournalError::io(path, &error))
}

/// Refuses claim serialization on a platform with no file lock.
///
/// Falling back to an unguarded claim would allow two recoveries to replay one
/// journal, so an unsupported platform reports the failure instead.
#[cfg(not(any(unix, windows)))]
fn lock_exclusively(_file: &File, path: &Utf8Path) -> Result<(), JournalError> {
    Err(JournalError::io(
        path,
        &io::Error::new(
            io::ErrorKind::Unsupported,
            "claim serialization needs an operating-system file lock",
        ),
    ))
}

/// Creates this process's claim, or reports that another claimant won.
fn create_claim_or_none(
    dir: &Dir,
    lock_name: &str,
    lock_path: &Utf8Path,
    identity: &dyn IdentitySource,
) -> Result<Option<JournalClaim>, JournalError> {
    match create_claim(dir, lock_name, lock_path, identity) {
        Ok(token) => Ok(confirmed_claim(dir, lock_name, lock_path, &token)),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(None),
        Err(error) => Err(JournalError::io(lock_path, &error)),
    }
}

/// Creates the claim file and records this process as its owner.
///
/// Returns the unique token written to the file, which the caller verifies
/// after creation. The token distinguishes two claimants even on a host where
/// `ProcessIdentity::current` is `None`.
fn create_claim(
    dir: &Dir,
    name: &str,
    path: &Utf8Path,
    identity: &dyn IdentitySource,
) -> io::Result<String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = dir.open_with(name, &options)?;
    let token = Uuid::new_v4().to_string();
    let owner = ClaimOwner {
        owner: identity.current(),
        token: Some(token.clone()),
    };
    let rendered = serde_json::to_string(&owner)
        .map_err(|error| io::Error::other(format!("the claim owner must serialize: {error}")))?;
    file.write_all(rendered.as_bytes())?;
    file.sync_all().map_err(|error| {
        io::Error::other(format!(
            "the claim owner could not be written to {path}: {error}"
        ))
    })?;
    Ok(token)
}

/// Returns the claim when the lock file still carries `token`.
fn confirmed_claim(
    dir: &Dir,
    lock_name: &str,
    lock_path: &Utf8Path,
    token: &str,
) -> Option<JournalClaim> {
    let is_ours = read_claim(dir, lock_name)
        .and_then(|claim| claim.token)
        .is_some_and(|written| written == token);
    if is_ours {
        Some(JournalClaim {
            path: lock_path.to_path_buf(),
        })
    } else {
        None
    }
}

/// What reading an existing claim file established.
enum ClaimBody {
    /// The body parsed and records whatever owner it names.
    Owner(ClaimOwner),
    /// The body is empty or unparsable, so it cannot prove an exit.
    Malformed,
    /// The file is not there any more.
    Missing,
}

/// Reads and classifies the body of an existing claim file.
fn read_claim_body(dir: &Dir, name: &str) -> ClaimBody {
    match dir.read_to_string(name) {
        Ok(contents) => serde_json::from_str::<ClaimOwner>(&contents)
            .map_or(ClaimBody::Malformed, ClaimBody::Owner),
        Err(error) if error.kind() == io::ErrorKind::NotFound => ClaimBody::Missing,
        Err(_) => ClaimBody::Malformed,
    }
}

/// Reads the owner record from an existing claim file, if it parses.
fn read_claim(dir: &Dir, name: &str) -> Option<ClaimOwner> {
    match read_claim_body(dir, name) {
        ClaimBody::Owner(owner) => Some(owner),
        ClaimBody::Malformed | ClaimBody::Missing => None,
    }
}

/// Serialized owner of a claim file.
#[derive(Deserialize, Serialize)]
struct ClaimOwner {
    /// Process that created the claim, when it could be identified.
    #[serde(default)]
    owner: Option<ProcessIdentity>,
    /// Unique identifier of one create attempt.
    ///
    /// Older claim files omit it; their body is only read to decide staleness,
    /// never to confirm ownership of a replacement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<String>,
}

/// An exclusive claim on one journal, released when dropped.
#[derive(Debug)]
pub struct JournalClaim {
    /// Path of the lock file.
    path: Utf8PathBuf,
}

impl Drop for JournalClaim {
    fn drop(&mut self) {
        if let Ok(Some(dir)) = open_parent_if_present(&self.path)
            && let Ok(name) = file_name(&self.path)
        {
            drop(dir.remove_file(name));
        }
    }
}
