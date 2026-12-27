//! Reading and classifying a claim file's body.
//!
//! The body records the owner and token a claimant wrote. Reading it is kept
//! separate from the locking, so the rules for a malformed or ownerless body
//! can be read on their own.

use std::io::{self, Read as _, Seek as _, SeekFrom};

use cap_std::fs_utf8::{Dir, File};
use serde::{Deserialize, Serialize};

use super::super::ProcessIdentity;

/// What reading an existing claim file established.
pub(super) enum ClaimBody {
    /// The body parsed and records whatever owner it names.
    Owner(ClaimOwner),
    /// The body is empty or unparsable, so it cannot prove an exit.
    Malformed,
    /// The body could not be read at all, so its age proves nothing about
    /// whether its holder exited.
    Unreadable,
    /// The file is not there any more.
    Missing,
}

/// Reads and classifies the body of an existing claim file.
pub(super) fn read_claim_body(dir: &Dir, name: &str) -> ClaimBody {
    match dir.read_to_string(name) {
        Ok(contents) => parse_claim_owner(&contents).map_or(ClaimBody::Malformed, ClaimBody::Owner),
        Err(error) if error.kind() == io::ErrorKind::NotFound => ClaimBody::Missing,
        Err(_) => ClaimBody::Unreadable,
    }
}

/// Reads the owner record from the locked claim handle this process created.
///
/// The handle is reused rather than reopening the path: on Windows an
/// exclusive lock can block a second handle, and the writer left the cursor at
/// the end after writing, so the handle is rewound first.
pub(super) fn read_locked_claim(file: &mut File) -> Option<ClaimOwner> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut contents = String::new();
    file.read_to_string(&mut contents).ok()?;
    parse_claim_owner(&contents)
}

/// Parses one claim body using the rules shared by every reader.
fn parse_claim_owner(contents: &str) -> Option<ClaimOwner> { serde_json::from_str(contents).ok() }

/// Serialized owner of a claim file.
#[derive(Deserialize, Serialize)]
pub(super) struct ClaimOwner {
    /// Process that created the claim, when it could be identified.
    #[serde(default)]
    pub(super) owner: Option<ProcessIdentity>,
    /// Unique identifier of one create attempt.
    ///
    /// Older claim files omit it; their body is only read to decide staleness,
    /// never to confirm ownership of a replacement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) token: Option<String>,
    /// Whether the claimant held the exclusive claim lock for its replay.
    ///
    /// Claims written before this field are treated as unheld, so they are
    /// reclaimed by owner liveness instead of by the lock alone; an ownerless
    /// claim from that era is refused.
    #[serde(default)]
    pub(super) locked: bool,
    /// Whether this body is a migration fence at the legacy claim path.
    ///
    /// The fence is valid JSON with no owner so older unlocked reclaimers,
    /// which rename or replace unrecognized or ownerless files only after
    /// checking an exited owner, leave it in place. New builds recognize the
    /// marker and keep their authoritative claim at the separate claim path.
    #[serde(default)]
    pub(super) fence: bool,
}
