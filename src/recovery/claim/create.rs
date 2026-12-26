//! Creating a new claim file and publishing it atomically.
//!
//! The body is written and synced to a private staging name before the
//! `.claim` path is published with a hard link, so another claimant never
//! observes a new claim with an empty or partial body.

use std::io::{self, Write};

#[cfg(unix)]
use cap_std::fs_utf8::OpenOptionsExt as _;
use cap_std::fs_utf8::{Dir, File, OpenOptions};
use uuid::Uuid;

use super::{
    super::IdentitySource,
    body::ClaimOwner,
    lock::{ClaimFileLock, lock_claim_file},
};

/// Failure creating a claim file.
pub(super) enum CreateClaimError {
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
pub(super) fn create_claim(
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
pub(super) fn write_claim_body(file: &mut File, rendered: &str) -> io::Result<()> {
    file.write_all(rendered.as_bytes())?;
    file.sync_all()
        .map_err(|error| io::Error::other(format!("the claim owner could not be synced: {error}")))
}
