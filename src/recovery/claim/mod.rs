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
//!
//! A claim file carrying a token but no owner — which is every claim on a host
//! without `/proc` — is not judged by the body at all. The claimant holds an
//! exclusive OS file lock on the claim file for the whole replay, so the
//! kernel releases it when the process exits, however it exits. A later
//! claimant proves the holder gone by taking that lock itself. A killed
//! recovery therefore never blocks its journal permanently, and a live one
//! can never lose its claim: only one process can hold the lock.
//!
//! An ownerless claim written by an older build did not hold that lock, so a
//! live one could otherwise be displaced. Those claims are taken over only
//! once the file is older than [`CLAIM_STALENESS_WINDOW`], a bounded wait that
//! no real replay exceeds.

use std::{
    io::{self, Write},
    time::Duration,
};

use camino::{Utf8Path, Utf8PathBuf};
#[cfg(unix)]
use cap_std::fs_utf8::OpenOptionsExt as _;
use cap_std::{
    ambient_authority,
    fs_utf8::{Dir, File, OpenOptions},
};
use uuid::Uuid;

use super::{
    IdentitySource,
    JournalError,
    JournalStore,
    Liveness,
    store::{file_name, open_parent_if_present},
};

/// Stable file whose advisory lock serializes claim creation and takeover.
///
/// The file is never removed: unlinking a locked file would let another
/// process create a different inode and serialize against nobody.
/// How old an unparsable claim file must be before a reclaimer may take it.
///
/// Sixty seconds is far longer than the create-then-write window a claimant
/// needs, so a body this old was abandoned by a crashed writer rather than
/// caught mid-write, yet a stale claim still becomes reclaimable without an
/// operator's help.
pub(crate) const MALFORMED_CLAIM_GRACE: Duration = Duration::from_secs(60);

/// How old an ownerless claim from an unlocked build must be before takeover.
///
/// A claim written by this build holds the exclusive claim lock, so a dead
/// holder is proven gone as soon as that lock can be taken, whatever the file's
/// age. A claim written before the lock existed records a token but no owner on
/// a host without `/proc`, and nothing in its body proves its holder gone.
/// Such a claim is taken over only once its body is this old. The window is
/// bounded and short enough not to block a journal for ever, yet far longer
/// than any real replay, which is what keeps a live unlocked holder safe. Two
/// live recoveries still never replay one journal: whichever reclaims first
/// holds the new lock, and the other cannot take it.
pub(crate) const CLAIM_STALENESS_WINDOW: Duration = Duration::from_secs(120);

impl JournalStore {
    /// Claims `path` for replay, or reports that another process holds it.
    ///
    /// The claim file is opened, locked, and filled in one step, so its body is
    /// never read from a file another claimant has already replaced.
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
    /// - `identity`: source of the process identity recorded in the claim body. Its
    ///   [`IdentitySource::current`] value is stored as the claim's owner, and a later claimant
    ///   takes the claim over once that recorded owner provably exited. `None` (a host without
    ///   `/proc`) records no owner; the claim is then reclaimed once its holder's OS lock is
    ///   released, or, for a claim written before that lock existed, after a bounded staleness
    ///   window. A claim is never taken over while a recovery is still holding it.
    ///
    /// The claim holds an exclusive OS file lock on the claim file for as long
    /// as it is alive. The kernel releases that lock when the process exits,
    /// however it exits, so a killed recovery never blocks its journal
    /// permanently; two live recoveries still cannot replay one journal,
    /// because only one can hold the lock.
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
        match create_claim(&dir, &lock_name, identity) {
            Ok(created) => Ok(confirmed_claim(
                &dir,
                &lock_name,
                &lock_path,
                (created.0.as_str(), created.1, created.2),
            )),
            Err(CreateClaimError::AlreadyExists) => {
                Self::reclaim_abandoned(&dir, &lock_name, &lock_path, identity)
            }
            Err(CreateClaimError::Io(error)) => Err(JournalError::io(&lock_path, &error)),
            Err(CreateClaimError::Identity(error)) => Err(JournalError::Identity(error)),
        }
    }

    /// Takes over a claim its holder no longer holds.
    ///
    /// The caller holds the serialization lock, so no other claimant can
    /// create a replacement between the check and the removal. The stale file
    /// is removed and a new claim created in its place; the new claim is then
    /// verified against the token this process wrote, so a claimant that loses
    /// the file after creating it does not believe it holds the journal.
    ///
    /// A claim is reclaimable when either:
    ///
    /// - this process can take the exclusive OS lock the holder takes for the whole replay. A live
    ///   holder keeps that lock until it drops the claim or dies, so taking it proves the holder
    ///   gone; or
    /// - the recorded owner provably exited; or
    /// - the body is malformed and older than [`MALFORMED_CLAIM_GRACE`], so a writer that died
    ///   mid-write is reclaimed while a live writer keeps its whole write window; or
    /// - the body records a token but no owner and is older than [`CLAIM_STALENESS_WINDOW`]. Such a
    ///   claim was written by a build that did not lock the file, so its holder cannot be proven
    ///   gone at once and a bounded window keeps a live one safe.
    ///
    /// A recorded owner that is alive or unidentified is never taken over.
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

mod body;
mod lock;

use body::{ClaimBody, ClaimOwner, read_claim, read_claim_body};
use lock::{
    ClaimFileLock,
    ClaimLock,
    ClaimSerialization,
    claim_lock_state,
    lock_claim_file,
    stale_beyond,
};

/// Reports whether a claim's holder is proven gone.
///
/// The exclusive claim lock is the strongest proof: a live claimant holds it
/// for the whole replay and the kernel releases it when the process dies, so a
/// lock this process can take means no live claimant holds the journal. A
/// holder that still has the lock is never taken over.
///
/// A claim written before the lock was held records no lock flag, so taking the
/// free lock proves nothing about its holder. Such a claim is reclaimed only
/// when its recorded owner exited, or, when no owner was recorded at all, once
/// its body is older than [`CLAIM_STALENESS_WINDOW`]. A malformed body is
/// judged by the shorter [`MALFORMED_CLAIM_GRACE`]: it can only be a writer
/// caught mid-write.
fn claim_is_reclaimable(dir: &Dir, lock_name: &str) -> bool {
    // A held lock is a live claimant, and an unreadable one is not proof that
    // its holder is gone. Only a free lock, or a missing file the body check
    // below settles, proceeds.
    if claim_lock_state(dir, lock_name) != ClaimLock::Free {
        return false;
    }
    match read_claim_body(dir, lock_name) {
        // The holder recorded that it kept the claim locked, and this process
        // has just taken that lock, so the holder exited. The recorded owner
        // adds nothing here: the kernel has already proven the process gone.
        ClaimBody::Owner(claim) if claim.locked => true,
        // A claim from a build that did not hold the lock. A live recorded
        // owner is never taken over, however old the file is; one with no
        // owner is reclaimed only after the staleness window.
        ClaimBody::Owner(claim) => claim.owner.map_or_else(
            || stale_beyond(dir, lock_name, CLAIM_STALENESS_WINDOW),
            |owner| owner.liveness() == Liveness::Exited,
        ),
        ClaimBody::Malformed => stale_beyond(dir, lock_name, MALFORMED_CLAIM_GRACE),
        ClaimBody::Missing => false,
    }
}

/// Creates this process's claim, or reports that another claimant won.
fn create_claim_or_none(
    dir: &Dir,
    lock_name: &str,
    lock_path: &Utf8Path,
    identity: &dyn IdentitySource,
) -> Result<Option<JournalClaim>, JournalError> {
    match create_claim(dir, lock_name, identity) {
        Ok((token, file, file_lock)) => Ok(confirmed_claim(
            dir,
            lock_name,
            lock_path,
            (token.as_str(), file, file_lock),
        )),
        Err(CreateClaimError::AlreadyExists) => Ok(None),
        Err(CreateClaimError::Io(error)) => Err(JournalError::io(lock_path, &error)),
        Err(CreateClaimError::Identity(error)) => Err(JournalError::Identity(error)),
    }
}

/// Failure creating a claim file.
enum CreateClaimError {
    /// A claim file already exists beside the journal.
    AlreadyExists,
    /// The file could not be opened, locked, or written.
    Io(io::Error),
    /// The current process identity could not be read.
    Identity(crate::recovery::IdentityReadError),
}

/// Creates the claim file, locks it, and records this process as its owner.
///
/// Returns the unique token written to the file, which the caller verifies
/// after creation. The token distinguishes two claimants even if a host records
/// no owner.
///
/// The lock is recorded in the body so a later claimant can tell this build
/// kept it from one written before the lock existed, and the locked handle is
/// handed back to be held for the whole replay.
fn create_claim(
    dir: &Dir,
    name: &str,
    identity: &dyn IdentitySource,
) -> Result<(String, File, ClaimFileLock), CreateClaimError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    // The capability checks the directory at open time; the owned handle is
    // kept so the exclusive lock stays held for the whole replay. A lock taken
    // on a dropped clone would be released by that close, which is why the
    // handle that holds the lock is the one stored on the claim.
    let mut file = match dir.open_with(name, &options) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Err(CreateClaimError::AlreadyExists);
        }
        Err(error) => return Err(CreateClaimError::Io(error)),
    };
    let file_lock = lock_claim_file(&file).map_err(CreateClaimError::Io)?;
    let owner = ClaimOwner {
        owner: match identity.current() {
            Ok(owner) => Some(owner),
            Err(crate::recovery::IdentityReadError::ProcUnavailable { .. }) => None,
            Err(error) => return Err(CreateClaimError::Identity(error)),
        },
        token: Some(Uuid::new_v4().to_string()),
        locked: true,
    };
    let token = owner.token.clone().unwrap_or_default();
    let rendered = serde_json::to_string(&owner).map_err(|error| {
        CreateClaimError::Io(io::Error::other(format!(
            "the claim owner must serialize: {error}"
        )))
    })?;
    file.write_all(rendered.as_bytes())
        .map_err(CreateClaimError::Io)?;
    file.sync_all().map_err(|error| {
        CreateClaimError::Io(io::Error::other(format!(
            "the claim owner could not be synced: {error}"
        )))
    })?;
    Ok((token, file, file_lock))
}

/// Returns the claim when the lock file still carries `token`.
///
/// The locked handle is kept on the claim so the kernel holds the exclusive
/// lock for the whole replay: a later claimant that can take the lock proves
/// this one exited, and one that cannot proves it is still running.
fn confirmed_claim(
    dir: &Dir,
    lock_name: &str,
    lock_path: &Utf8Path,
    (token, lock, file_lock): (&str, File, ClaimFileLock),
) -> Option<JournalClaim> {
    let is_ours = read_claim(dir, lock_name)
        .and_then(|claim| claim.token)
        .is_some_and(|written| written == token);
    if !is_ours {
        // A claim that no longer carries this process's token is not held, so
        // the lock is dropped rather than leaked.
        return None;
    }
    Some(JournalClaim {
        path: lock_path.to_path_buf(),
        lock: Some(lock),
        file_lock: Some(file_lock),
    })
}

/// An exclusive claim on one journal, released when dropped.
///
/// The claim owns the locked file handle, so the exclusive lock it took is held
/// for as long as the claim is alive. A later claimant proves this holder gone
/// by taking that lock; the kernel releases it even when the process is killed
/// and its `Drop` never runs.
#[derive(Debug)]
pub struct JournalClaim {
    /// Path of the lock file.
    path: Utf8PathBuf,
    /// Locked handle that keeps the claim held for the whole replay.
    ///
    /// `Option` so `Drop` can close it before removing the file: closing the
    /// handle releases the exclusive lock on every platform, and Windows may
    /// refuse to remove a file that is still open.
    lock: Option<File>,
    /// Platform handle holding the exclusive lock.
    ///
    /// On Windows this is the converted handle that holds `LockFileEx`; on
    /// Unix it is empty because `lock` holds the `flock`. It is dropped before
    /// `lock` so both handles close before the claim file is removed.
    file_lock: Option<ClaimFileLock>,
}

impl Drop for JournalClaim {
    fn drop(&mut self) {
        self.file_lock = None;
        drop(self.lock.take());
        if let Ok(Some(dir)) = open_parent_if_present(&self.path)
            && let Ok(name) = file_name(&self.path)
        {
            drop(dir.remove_file(name));
        }
    }
}
