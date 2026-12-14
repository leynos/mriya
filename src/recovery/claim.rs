//! Exclusive claims on recovery journals.
//!
//! A claim is a lock file created beside the journal. Holding it across the
//! owner check and the replay is what stops two `mriya recover` processes from
//! replaying the same journal at once.

use std::io::{self, Write};

use camino::{Utf8Path, Utf8PathBuf};
#[cfg(unix)]
use cap_std::fs_utf8::OpenOptionsExt as _;
use cap_std::{
    ambient_authority,
    fs_utf8::{Dir, OpenOptions},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    JournalError,
    JournalStore,
    Liveness,
    ProcessIdentity,
    store::{file_name, open_parent_if_present},
};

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
    /// a reason other than an existing claim.
    pub fn claim(&self, path: &Utf8Path) -> Result<Option<JournalClaim>, JournalError> {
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
        match create_claim(&dir, &lock_name, &lock_path) {
            Ok(token) => Ok(confirmed_claim(&dir, &lock_name, &lock_path, &token)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                Self::reclaim_abandoned(&dir, &lock_name, &lock_path)
            }
            Err(error) => Err(JournalError::io(&lock_path, &error)),
        }
    }

    /// Takes over a claim whose recorded owner provably exited.
    ///
    /// The takeover moves the stale lock to a unique tombstone name before
    /// creating a replacement. A rename of one source succeeds once, so when
    /// two reclaimers race the loser sees `NotFound` and leaves the claim to
    /// the winner instead of deleting a lock that was recreated in between.
    /// The displaced file is re-read before the replacement is created: a live
    /// owner there means the stale lock was replaced while this process was
    /// reading it, and the takeover must stop rather than steal a live claim.
    /// The new claim is then verified against the token this process wrote, so
    /// a claimant that loses the file after creating it does not believe it
    /// holds the journal.
    ///
    /// A holder whose owner was not recorded, or whose liveness cannot be
    /// read, might still be running. Two forced recoveries on such a claim
    /// would then replay one journal, so a claimant that cannot prove the
    /// holder exited leaves the claim alone. An empty or malformed body is
    /// different: it can only be a create that has not written its owner yet,
    /// and the token check stops that writer from trusting a stolen claim.
    fn reclaim_abandoned(
        dir: &Dir,
        lock_name: &str,
        lock_path: &Utf8Path,
    ) -> Result<Option<JournalClaim>, JournalError> {
        if !holder_provably_exited(dir, lock_name) {
            return Ok(None);
        }
        let tombstone = format!(".{lock_name}.stale-{}", Uuid::new_v4().simple());
        match dir.rename(lock_name, dir, &tombstone) {
            Ok(()) => {}
            // Another reclaimer moved the lock first; it owns the takeover.
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(JournalError::io(lock_path, &error)),
        }
        let claimed = if displaced_holder_may_be_live(dir, &tombstone) {
            // The owner changed between the check above and the rename, so a
            // live claimant was displaced. Do not create a competing lock.
            Ok(None)
        } else {
            create_claim_or_none(dir, lock_name, lock_path)
        };
        // The displaced inode is unreferenced by the lock name now; failing to
        // remove it leaves only a harmless dot-file.
        drop(dir.remove_file(&tombstone));
        claimed
    }
}

/// Reports whether the claim on `lock_name` provably belongs to a dead process.
///
/// A claim that is absent, unreadable without an owner, or whose owner is live
/// or unidentified does not prove the holder exited, so it is never taken over.
fn holder_provably_exited(dir: &Dir, lock_name: &str) -> bool {
    read_claim(dir, lock_name).is_none_or(|claim| {
        claim
            .owner
            .is_some_and(|owner| owner.liveness() == Liveness::Exited)
    })
}

/// Reports whether the displaced claim read back from `tombstone` may be live.
///
/// An unreadable tombstone cannot prove the displaced holder exited; the first
/// check already proved it for a parseable body, and an empty body belongs to
/// a create the token check still excludes.
fn displaced_holder_may_be_live(dir: &Dir, tombstone: &str) -> bool {
    read_claim(dir, tombstone).is_some_and(|claim| {
        claim
            .owner
            .is_none_or(|owner| owner.liveness() != Liveness::Exited)
    })
}

/// Creates this process's claim, or reports that another claimant won.
fn create_claim_or_none(
    dir: &Dir,
    lock_name: &str,
    lock_path: &Utf8Path,
) -> Result<Option<JournalClaim>, JournalError> {
    match create_claim(dir, lock_name, lock_path) {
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
fn create_claim(dir: &Dir, name: &str, path: &Utf8Path) -> io::Result<String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = dir.open_with(name, &options)?;
    let token = Uuid::new_v4().to_string();
    let owner = ClaimOwner {
        owner: ProcessIdentity::current(),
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

/// Reads the owner record from an existing claim file.
///
/// An empty or malformed body returns `None`: a claimant writes the body right
/// after creating the file, so such a file is either mid-write or abandoned.
fn read_claim(dir: &Dir, name: &str) -> Option<ClaimOwner> {
    let contents = dir.read_to_string(name).ok()?;
    serde_json::from_str::<ClaimOwner>(&contents).ok()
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
