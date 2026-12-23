//! Migration fence at the legacy claim path.
//!
//! The fence is valid JSON with no owner so older reclaimers leave it in
//! place. Publishing it is kept apart from claim operations to keep the claim
//! module within its size limit.

use std::io;

use camino::Utf8Path;
#[cfg(unix)]
use cap_std::fs_utf8::OpenOptionsExt as _;
use cap_std::fs_utf8::{Dir, OpenOptions};
use uuid::Uuid;

use super::{
    body::{ClaimBody, read_claim_body},
    create::write_claim_body,
};
use crate::recovery::JournalError;

/// Body written at the legacy claim path to exclude older reclaimers.
///
/// It is valid JSON with no owner, so an older reclaimer's owner check holds
/// the file instead of renaming or replacing it. New builds recognize the
/// marker and keep their authoritative claim at the `.claim` path.
const LEGACY_FENCE_BODY: &str = r#"{"fence":true}"#;

/// Classifies the file at the legacy claim path before a new claim is made.
enum LegacyFile {
    /// The path already holds the migration fence.
    Fence,
    /// The path is absent and can receive a fence.
    Absent,
}

/// Classifies the file at the legacy claim path, refusing anything that is not
/// a fence.
///
/// Any non-fence file there is a claim from an older build, including an
/// exited-owner claim an older reclaimer may already have read and paused
/// before replacing. Refusing every such file gives an explicit migration
/// boundary: a new recovery cannot begin replay while an older reclaimer could
/// still take over or remove the claim. Malformed and unreadable files keep
/// their refusal as well, because age cannot prove their writer exited.
fn legacy_file(
    dir: &Dir,
    legacy_name: &str,
    legacy_path: &Utf8Path,
) -> Result<LegacyFile, JournalError> {
    match read_claim_body(dir, legacy_name) {
        ClaimBody::Owner(claim) if claim.fence => Ok(LegacyFile::Fence),
        ClaimBody::Owner(_) => Err(JournalError::UnfencedLegacyClaim {
            path: legacy_path.to_path_buf(),
        }),
        ClaimBody::Malformed | ClaimBody::Unreadable => Err(JournalError::MalformedClaim {
            path: legacy_path.to_path_buf(),
        }),
        ClaimBody::Missing => Ok(LegacyFile::Absent),
    }
}

/// Classifies the legacy claim path without publishing anything yet.
///
/// The claim path is checked before a journal migration so a malformed,
/// unreadable, or older claim is refused without rewriting the journal.
pub(super) fn check_legacy_boundary(
    dir: &Dir,
    legacy_name: &str,
    legacy_path: &Utf8Path,
) -> Result<(), JournalError> {
    legacy_file(dir, legacy_name, legacy_path).map(|_| ())
}

/// Requires the migration fence to still stand at the legacy claim path.
///
/// A held authoritative claim relies on the fence to stop older reclaimers
/// from publishing a legacy claim beside it. An older reclaimer that paused
/// before the fence was published can later rename the fence away, so replay
/// verifies the fence again before any provider cleanup starts.
pub(super) fn require_legacy_fence(
    dir: &Dir,
    legacy_name: &str,
    legacy_path: &Utf8Path,
) -> Result<(), JournalError> {
    match legacy_file(dir, legacy_name, legacy_path)? {
        LegacyFile::Fence => Ok(()),
        LegacyFile::Absent => Err(JournalError::MissingLegacyFence {
            path: legacy_path.to_path_buf(),
        }),
    }
}

/// Ensures a migration fence exists at the legacy claim path.
///
/// A fence already present is accepted. Otherwise the fence is published and
/// the path is classified again, so a file that appeared in between is reported
/// with the refusal its contents require.
pub(super) fn ensure_legacy_fence(
    dir: &Dir,
    legacy_name: &str,
    legacy_path: &Utf8Path,
) -> Result<(), JournalError> {
    for _ in 0..2 {
        if fence_step(dir, legacy_name, legacy_path)? {
            return Ok(());
        }
    }
    Err(JournalError::io(
        legacy_path,
        &io::Error::other("the claim migration fence changed while being published"),
    ))
}

/// Verifies the fence, or publishes it when the legacy path is absent.
///
/// Returns `false` when a concurrent writer claimed the path between the read
/// and the publish, so the caller can classify the new contents.
fn fence_step(dir: &Dir, legacy_name: &str, legacy_path: &Utf8Path) -> Result<bool, JournalError> {
    match legacy_file(dir, legacy_name, legacy_path)? {
        LegacyFile::Fence => Ok(true),
        LegacyFile::Absent => match publish_fence(dir, legacy_name) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(JournalError::io(legacy_path, &error)),
        },
    }
}

/// Publishes the legacy-path fence atomically from a synced staging file.
fn publish_fence(dir: &Dir, legacy_name: &str) -> io::Result<()> {
    let staging = format!(".{legacy_name}.fence-{}.new", Uuid::new_v4().simple());
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = dir.open_with(&staging, &options)?;
    let result = write_claim_body(&mut file, LEGACY_FENCE_BODY)
        .and_then(|()| dir.hard_link(&staging, dir, legacy_name));
    drop(dir.remove_file(&staging));
    result
}
