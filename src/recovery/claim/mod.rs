//! Exclusive claims on recovery journals.
//!
//! A claim is a lock file created beside the journal. Holding it across the
//! owner check and the replay is what stops two `mriya recover` processes from
//! replaying the same journal at once.
//!
//! The authoritative claim lives at `.<journal>.claim`. A migration fence at
//! the older `.<journal>.lock` path is valid JSON with no recorded owner. A
//! reclaimer starting while it is present leaves it in place and cannot create
//! its own claim beside the current one. One that already read an exited-owner
//! claim can still rename the fence, so before granting a claim this build
//! replaces a replayable version-1 journal with a migration barrier directory
//! holding `record.json` at the migrated schema version. An older build cannot
//! read, rename over, or list the barrier, so an older recovery that already
//! loaded the version-1 record cannot rewrite the journal or start cleanup
//! beside the new claim. Replayable means the owner provably exited, or
//! `--force` admits an ownerless or unidentified-owner journal; a live owner is
//! never migrated. The fence is published before the first new-format claim and
//! kept after release; removing an older claim file without checking for
//! running older recoveries is never done implicitly. An older recovery already
//! inside cleanup cannot be stopped, so the user guide requires confirming no
//! older recovery is running before a current one starts, and keeping older
//! recoveries stopped during migration without atomic exchange.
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

use std::io;

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{
    ambient_authority,
    fs_utf8::{Dir, File},
};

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
        self.claim_for_replay(path, identity, false)
    }

    /// Claims `path` for replay with the operator's force policy.
    ///
    /// This is [`Self::claim`] for the recovery engine, which passes `force`
    /// so a version-1 journal admitted to replay by `--force` is migrated to
    /// the schema version older builds reject before the claim is granted.
    /// Without that migration an older build could remove the fence after
    /// verification, create its own claim, and replay the ownerless journal
    /// concurrently. A live owner is never migrated, even when `force` is set.
    ///
    /// # Parameters
    ///
    /// - `path`: journal file to claim.
    /// - `identity`: source of the process identity recorded in the claim body.
    /// - `force`: whether the caller's replay policy admits an ownerless or unidentified-owner
    ///   journal.
    ///
    /// # Returns
    ///
    /// Same as [`Self::claim`].
    ///
    /// # Errors
    ///
    /// Same failures as [`Self::claim`], plus any I/O or serialization failure
    /// while migrating a forced ownerless or unidentified-owner version-1
    /// journal.
    pub fn claim_for_replay(
        &self,
        path: &Utf8Path,
        identity: &dyn IdentitySource,
        force: bool,
    ) -> Result<Option<JournalClaim>, JournalError> {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_str().is_empty())
            .unwrap_or_else(|| Utf8Path::new("."));
        let journal_name = file_name(path)?;
        let name = journal_name;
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
        check_legacy_boundary(&dir, &legacy_name, &legacy_path)?;
        if let Some(decision) = existing_claim_decision(&dir, &claim_name) {
            match decision {
                ReclaimDecision::Held => {
                    ensure_legacy_fence(&dir, &legacy_name, &legacy_path)?;
                    return Ok(None);
                }
                ReclaimDecision::UnfencedLegacy => {
                    return Err(JournalError::UnfencedLegacyClaim { path: claim_path });
                }
                ReclaimDecision::Malformed => {
                    return Err(JournalError::MalformedClaim { path: claim_path });
                }
                ReclaimDecision::Takeover => {}
            }
        }
        // Older reclaimers that read the previous claim before this process
        // arrived can still resume and rename the fence. Migrating a
        // replayable journal's schema version before granting the claim makes
        // every older build reject it at load, so a stale older reclaimer
        // cannot replay concurrently with this claim. Forced replay of an
        // ownerless or unidentified-owner journal is migrated for the same
        // reason: the older build accepts `--force` too.
        migrate_journal_version(&dir, name, path, force)?;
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
mod create;
mod fence;
mod lock;
mod migrate;

use body::{ClaimBody, ClaimOwner, read_claim_body};
use confirm::confirmed_claim;
use create::{CreateClaimError, create_claim};
use fence::{check_legacy_boundary, ensure_legacy_fence, require_legacy_fence};
use lock::{ClaimFileLock, ClaimLock, ClaimSerialization, claim_lock_state};
use migrate::migrate_journal_version;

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

/// Returns the takeover decision for an existing authoritative claim file.
///
/// `None` means no `.claim` file exists, so the caller may create one. A file
/// that exists empty, malformed, unreadable, or ownerless yields the matching
/// refusal decision rather than being treated as absent.
fn existing_claim_decision(dir: &Dir, lock_name: &str) -> Option<ReclaimDecision> {
    if matches!(read_claim_body(dir, lock_name), ClaimBody::Missing) {
        return None;
    }
    Some(reclaim_decision(dir, lock_name))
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
        Some(owner) if matches!(owner.liveness(), Ok(Liveness::Exited)) => {
            ReclaimDecision::Takeover
        }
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

impl JournalClaim {
    /// Verifies the legacy-path migration fence still stands while this claim
    /// is held.
    ///
    /// Older reclaimers that paused before the fence was published can still
    /// rename it away, which would let another older claimant publish a legacy
    /// claim beside this one. Replay calls this before starting cleanup so a
    /// missing or replaced fence refuses to continue.
    ///
    /// # Errors
    ///
    /// Returns [`JournalError::MissingLegacyFence`] when the fence path is
    /// absent, [`JournalError::UnfencedLegacyClaim`] when it holds anything
    /// other than the fence, [`JournalError::MalformedClaim`] when its body is
    /// unreadable, and [`JournalError::Io`] when the claim directory cannot be
    /// opened.
    pub fn verify_legacy_fence(&self) -> Result<(), JournalError> {
        let parent = self
            .path
            .parent()
            .filter(|parent| !parent.as_str().is_empty())
            .unwrap_or_else(|| Utf8Path::new("."));
        let claim_name = file_name(&self.path)?;
        let legacy_name = legacy_name_from_claim(claim_name).ok_or_else(|| JournalError::Io {
            path: self.path.clone(),
            message: String::from("the claim path does not carry the expected suffix"),
        })?;
        let dir = Dir::open_ambient_dir(parent, ambient_authority())
            .map_err(|error| JournalError::io(parent, &error))?;
        let legacy_path = parent.join(&legacy_name);
        require_legacy_fence(&dir, &legacy_name, &legacy_path)
    }
}

/// Returns the legacy claim name corresponding to a `.claim` file name.
fn legacy_name_from_claim(claim_name: &str) -> Option<String> {
    let stem = claim_name.strip_suffix(".claim")?;
    Some(format!("{stem}.lock"))
}
