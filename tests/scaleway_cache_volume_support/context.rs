//! Error context for the live cache flow's test volume.
//!
//! The flow creates one tagged volume and deletes it after the lifetimes. A
//! failure before that point leaves the volume for the janitor; a failure
//! while confirming the deletion must not claim the volume was retained.

/// Describes a test volume left behind by a failure before deletion.
///
/// A failed lifetime can leave the volume attached to a retained server, so
/// the flow does not delete it. The test-run tag lets the janitor sweep it
/// once the server is gone.
pub(super) fn retained_volume_note(volume_id: &str) -> String {
    format!(
        concat!(
            "test volume {} was retained because the failure may have left ",
            "it attached; its test-run tag lets the janitor sweep it once ",
            "the server is gone"
        ),
        volume_id
    )
}

/// Describes a deleted test volume whose disappearance was not confirmed.
///
/// The delete request completed, so the volume may already be gone; this is
/// not a retention claim.
pub(super) fn unconfirmed_deletion_note(volume_id: &str) -> String {
    format!(
        "the delete request for cache volume {volume_id} succeeded, but its disappearance could not be confirmed"
    )
}
