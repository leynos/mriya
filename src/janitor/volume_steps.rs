//! Volume attachment checks for the janitor sweep.
//!
//! A tagged server that still has a volume attached cannot be deleted safely:
//! the CLI's server delete does not detach the cache first, so the provider
//! would delete the volume with the server. These checks run before any
//! deletion and treat a missing attachment list as unknown, not detached.

use super::{JanitorError, ScwServer, ScwVolume, types::reference_ids};

/// Fails unless no volume is attached to a tagged server.
///
/// The check covers untagged volumes too: a tagged test server may use an
/// existing configured cache that has no test-run tag. A missing
/// attachment list is unknown, so the sweep refuses rather than deleting
/// the server.
pub(super) fn ensure_no_tagged_server_attachments(
    servers: &[ScwServer],
    volumes: &[ScwVolume],
) -> Result<(), JanitorError> {
    let server_ids = servers
        .iter()
        .map(|server| server.id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    for volume in volumes {
        let attached = volume_attachment(volume)?
            .into_iter()
            .filter(|id| server_ids.contains(id.as_str()))
            .collect::<Vec<_>>();
        if !attached.is_empty() {
            return Err(JanitorError::VolumeAttached {
                volume_id: volume.id.clone(),
                references: attached,
            });
        }
    }
    Ok(())
}

/// Returns every attached resource identifier, or an unknown-state error.
pub(super) fn volume_attachment(volume: &ScwVolume) -> Result<Vec<String>, JanitorError> {
    volume.references.as_ref().map_or_else(
        || {
            Err(JanitorError::AttachmentUnknown {
                volume_id: volume.id.clone(),
            })
        },
        |references| {
            reference_ids(references)
                .map(|ids| ids.into_iter().map(str::to_owned).collect())
                .ok_or_else(|| JanitorError::AttachmentUnknown {
                    volume_id: volume.id.clone(),
                })
        },
    )
}

/// Fails unless every listed volume is known to be detached.
///
/// The check runs before any server deletion: the CLI's server delete does
/// not detach the cache first, so destroying the server could take the
/// volume with it. A missing attachment list is unknown, not detached.
pub(super) fn ensure_volumes_detached(volumes: &[ScwVolume]) -> Result<(), JanitorError> {
    for volume in volumes {
        let attached = volume_attachment(volume)?;
        if !attached.is_empty() {
            return Err(JanitorError::VolumeAttached {
                volume_id: volume.id.clone(),
                references: attached,
            });
        }
    }
    Ok(())
}
