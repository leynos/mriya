//! Exclusive claims on recovery journals.
//!
//! A claim is a lock file created beside the journal. Holding it across the
//! owner check and the replay is what stops two `mriya recover` processes from
//! replaying the same journal at once.
//!
//! The authoritative claim lives at `.<journal>.claim`. A stable migration
//! fence at the older `.<journal>.lock` path contains valid JSON with no
//! recorded owner. Older reclaimers read that path, see no exited owner, and
//! leave the fence in place, so they cannot rename or remove the current
//! claim. The fence is published before the first new-format claim and is kept
//! after the claim is released; removing an older claim file without checking
//! for running older recoveries is never done implicitly.
//!
//! Creating or taking over the authoritative claim is serialized by an OS
//! advisory lock on `.claims.lock` in the journal directory for the whole
//! check-and-create step. A claim from the current build holds an exclusive OS
//! lock on its `.claim` file for the whole replay, so a later claimant proves
//! the holder gone by taking that lock itself, even on a host without `/proc`
//! or after the process was killed.
//!
//! Any non-fence file at the legacy path is refused with
//! [`JournalError::UnfencedLegacyClaim`], including an exited-owner claim: an
//! older reclaimer may already have read that owner and paused before
//! replacing the file, so replacing it would permit two replays. An empty,
//! malformed, or unreadable file at either path is refused with
//! [`JournalError::MalformedClaim`] because age cannot prove its writer
//! exited. In each refusal the operator confirms no older or current recovery
//! is running, removes the named file, and retries.

use std::io::{self, Write};

use camino::{Utf8Path, Utf8PathBuf};
#[cfg(unix)]
use cap_std::fs_utf8::OpenOptionsExt as _;
use cap_std::{
    ambient_authority,
    fs_utf8::{Dir, File, OpenOptions},
};
use uuid::Uuid;

use super::{IdentitySource, JournalError, JournalStore, Liveness, store::file_name};

/// Stable file whose advisory lock serializes claim creation and takeover.
///
/// The file is never removed: unlinking a locked file would let another
/// process create a different inode and serialize against nobody.
impl JournalStore {
    /// Claims `path` for replay, or reports that another process holds it.
    ///
    /// The authoritative claim is published atomically beside the journal
    /// under `.<journal>.claim`, behind a migration fence at the older
    /// `.<journal>.lock` path. The claim is what makes the owner check and the
    /// replay atomic: without it two `mriya recover` processes could both read
    /// an abandoned owner and then replay the same journal, with the second
    /// acting on resources the first already deleted.
    ///
    /// # Parameters
    ///
    /// - `path`: journal file to claim.
    /// - `identity`: source of the process identity recorded in the claim body. Its
    ///   [`IdentitySource::current`] value is stored as the claim's owner, and a later claimant
    ///   takes the claim over once that recorded owner provably exited. A host without `/proc`
    ///   records no owner; the claim is then reclaimed once its holder's OS lock is released. A
    ///   claim is never taken over while a recovery is still holding it.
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
    /// or fence cannot be written. Returns
    /// [`JournalError::UnfencedLegacyClaim`] when the migration fence finds a
    /// non-fence legacy claim at the older path. Returns
    /// [`JournalError::MalformedClaim`] when an existing claim body is empty,
    /// malformed, or unreadable and cannot be proven abandoned.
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
        let legacy_name = format!(".{name}.lock");
        let claim_name = format!(".{name}.claim");
        Dir::create_ambient_dir_all(parent, ambient_authority())
            .map_err(|err| JournalError::io(parent, &err))?;
        let dir = Dir::open_ambient_dir(parent, ambient_authority())
            .map_err(|err| JournalError::io(parent, &err))?;
        let legacy_path = parent.join(&legacy_name);
        let claim_path = parent.join(&claim_name);
        // Held for the whole create-or-take-over step, so no other claimant can
        // interleave between reading a claim's body and acting on it.
        let _serialization = ClaimSerialization::acquire(&dir, parent)?;
        ensure_legacy_fence(&dir, &legacy_name, &legacy_path)?;
        match create_claim(&dir, &claim_name, identity) {
            Ok((token, file, file_lock)) => {
                Ok(confirmed_claim(&claim_path, &token, file, file_lock))
            }
            Err(CreateClaimError::AlreadyExists) => {
                Self::reclaim_abandoned(&dir, &claim_name, &claim_path, identity)
            }
            Err(CreateClaimError::Io(error)) => Err(JournalError::io(&claim_path, &error)),
            Err(CreateClaimError::Identity(error)) => Err(JournalError::Identity(error)),
        }
    }

    /// Takes over an authoritative `.claim` its holder no longer holds.
    ///
    /// The caller holds the serialization lock and has already verified the
    /// migration fence, so no other new claimant can create a replacement
    /// between the check and the removal. The stale `.claim` is removed and a
    /// new claim created in its place; the new claim is then verified against
    /// the token this process wrote.
    ///
    /// A claim is reclaimable when this process can take the exclusive OS lock
    /// the holder keeps for the whole replay, or when its recorded owner
    /// provably exited. A recorded owner that is alive or unidentified is never
    /// taken over. Empty, malformed, or unreadable bodies are refused with
    /// [`JournalError::MalformedClaim`], and ownerless bodies with
    /// [`JournalError::UnfencedLegacyClaim`].
    fn reclaim_abandoned(
        dir: &Dir,
        lock_name: &str,
        lock_path: &Utf8Path,
        identity: &dyn IdentitySource,
    ) -> Result<Option<JournalClaim>, JournalError> {
        match reclaim_decision(dir, lock_name) {
            ReclaimDecision::Held => return Ok(None),
            ReclaimDecision::UnfencedLegacy => {
                return Err(JournalError::UnfencedLegacyClaim {
                    path: lock_path.to_path_buf(),
                });
            }
            ReclaimDecision::Malformed => {
                return Err(JournalError::MalformedClaim {
                    path: lock_path.to_path_buf(),
                });
            }
            ReclaimDecision::Takeover => {}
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
mod confirm;
mod fence;
mod lock;

use body::{ClaimBody, ClaimOwner, read_claim_body};
use confirm::confirmed_claim;
use fence::ensure_legacy_fence;
use lock::{ClaimFileLock, ClaimLock, ClaimSerialization, claim_lock_state, lock_claim_file};

/// What taking over a claim established about its holder.
enum ReclaimDecision {
    /// The holder is proven gone, so a replacement claim may be created.
    Takeover,
    /// The holder may still be live, so no takeover may happen.
    Held,
    /// An ownerless claim from an unlocked build cannot be proven abandoned.
    UnfencedLegacy,
    /// The body is empty, malformed, or unreadable, so its writer may still be live.
    Malformed,
}

/// Decides whether a claim's holder is proven gone.
///
/// The exclusive claim lock is the strongest proof: a live claimant holds it
/// for the whole replay and the kernel releases it when the process dies, so a
/// lock this process can take means no live claimant holds the journal. A
/// holder that still has the lock is never taken over.
///
/// A `.claim` body written without a held lock records no lock flag, so taking
/// the free lock proves nothing about its holder. Such a claim is reclaimed
/// only when its recorded owner exited. When no owner was recorded at all,
/// nothing proves the holder gone, so the decision is
/// [`ReclaimDecision::UnfencedLegacy`]. The legacy `.lock` path never reaches
/// this decision: its migration fence is checked before any claim operation.
/// An empty, malformed, or unreadable body is never reclaimed: it may be a
/// writer, including an older unlocked build, that has not yet written its
/// owner. Refusing names the file so the operator can act.
fn reclaim_decision(dir: &Dir, lock_name: &str) -> ReclaimDecision {
    // A held lock is a live claimant, and an unreadable one is not proof that
    // its holder is gone. Only a free lock, or a missing file the body check
    // below settles, proceeds.
    if claim_lock_state(dir, lock_name) != ClaimLock::Free {
        return ReclaimDecision::Held;
    }
    match read_claim_body(dir, lock_name) {
        ClaimBody::Owner(claim) => owner_reclaim_decision(&claim),
        ClaimBody::Malformed | ClaimBody::Unreadable => ReclaimDecision::Malformed,
        ClaimBody::Missing => ReclaimDecision::Held,
    }
}

/// Decides takeover for a body that parsed as an owner record.
///
/// The holder recorded that it kept the claim locked, and this process has
/// just taken that lock, so the holder exited. The recorded owner adds
/// nothing then: the kernel has already proven the process gone.
///
/// A claim from a build that did not hold the lock is reclaimed only when
/// its recorded owner is proven exited. A live or unidentified owner is
/// never taken over; an ownerless one cannot be proven gone at all.
fn owner_reclaim_decision(claim: &ClaimOwner) -> ReclaimDecision {
    if claim.locked {
        return ReclaimDecision::Takeover;
    }
    match claim.owner.as_ref() {
        Some(owner) if owner.liveness() == Liveness::Exited => ReclaimDecision::Takeover,
        Some(_) => ReclaimDecision::Held,
        None => ReclaimDecision::UnfencedLegacy,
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
        Ok((token, file, file_lock)) => Ok(confirmed_claim(lock_path, &token, file, file_lock)),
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
/// The complete body is written and synced to a private staging name before
/// the `.claim` path is published with a hard link, so another claimant never
/// observes a new claim with an empty or partial body. The separate
/// `.claim` path and the legacy-path fence keep older reclaimers from seeing
/// or displacing the new claim during creation.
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
    let owner = ClaimOwner {
        owner: match identity.current() {
            Ok(owner) => Some(owner),
            Err(crate::recovery::IdentityReadError::ProcUnavailable { .. }) => None,
            Err(error) => return Err(CreateClaimError::Identity(error)),
        },
        token: Some(Uuid::new_v4().to_string()),
        locked: true,
        fence: false,
    };
    let token = owner.token.clone().unwrap_or_default();
    let rendered = serde_json::to_string(&owner).map_err(|error| {
        CreateClaimError::Io(io::Error::other(format!(
            "the claim owner must serialize: {error}"
        )))
    })?;
    let staging = format!(".{name}.{}.new", Uuid::new_v4().simple());
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = dir
        .open_with(&staging, &options)
        .map_err(CreateClaimError::Io)?;
    // The capability checks the directory at open time; the owned handle is
    // kept so the exclusive lock stays held for the whole replay. The lock is
    // taken on the staged inode before the claim path is published.
    let file_lock = match lock_claim_file(&file) {
        Ok(lock) => lock,
        Err(error) => {
            drop(dir.remove_file(&staging));
            return Err(CreateClaimError::Io(error));
        }
    };
    if let Err(error) = write_claim_body(&mut file, &rendered) {
        drop(dir.remove_file(&staging));
        return Err(CreateClaimError::Io(error));
    }
    let published = dir.hard_link(&staging, dir, name);
    // The claim path now shares the inode and lock; the staging name is only
    // needed to publish it. Removing it cannot affect the published claim.
    drop(dir.remove_file(&staging));
    match published {
        Ok(()) => Ok((token, file, file_lock)),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            Err(CreateClaimError::AlreadyExists)
        }
        Err(error) => Err(CreateClaimError::Io(error)),
    }
}

/// Writes and syncs the claim body before its path is published.
fn write_claim_body(file: &mut File, rendered: &str) -> io::Result<()> {
    file.write_all(rendered.as_bytes())?;
    file.sync_all()
        .map_err(|error| io::Error::other(format!("the claim owner could not be synced: {error}")))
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
