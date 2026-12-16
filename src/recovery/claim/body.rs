//! Reading and classifying a claim file's body.
//!
//! The body records the owner and token a claimant wrote. Reading it is kept
//! separate from the locking, so the rules for a malformed or ownerless body
//! can be read on their own.

use std::io;

use cap_std::fs_utf8::Dir;
use serde::{Deserialize, Serialize};

use super::super::ProcessIdentity;

/// What reading an existing claim file established.
pub(super) enum ClaimBody {
    /// The body parsed and records whatever owner it names.
    Owner(ClaimOwner),
    /// The body is empty or unparsable, so it cannot prove an exit.
    Malformed,
    /// The file is not there any more.
    Missing,
}

/// Reads and classifies the body of an existing claim file.
pub(super) fn read_claim_body(dir: &Dir, name: &str) -> ClaimBody {
    match dir.read_to_string(name) {
        Ok(contents) => serde_json::from_str::<ClaimOwner>(&contents)
            .map_or(ClaimBody::Malformed, ClaimBody::Owner),
        Err(error) if error.kind() == io::ErrorKind::NotFound => ClaimBody::Missing,
        Err(_) => ClaimBody::Malformed,
    }
}

/// Reads the owner record from an existing claim file, if it parses.
pub(super) fn read_claim(dir: &Dir, name: &str) -> Option<ClaimOwner> {
    match read_claim_body(dir, name) {
        ClaimBody::Owner(owner) => Some(owner),
        ClaimBody::Malformed | ClaimBody::Missing => None,
    }
}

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
    /// reclaimed by owner liveness or the staleness window instead of by the
    /// lock alone.
    #[serde(default)]
    pub(super) locked: bool,
}
