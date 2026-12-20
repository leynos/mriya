//! Persistence half of create-time recording.
//!
//! The persistence step performs no provider request: the caller resolves the
//! root volume's storage family and passes the result here, so the recording
//! rules can be exercised against an in-memory ledger without HTTP.

use super::{RecordCreateError, volume_kind};
use crate::{
    ownership::{Disposition, ResourceLedger, ResourceRef, StorageFamily, classify_unrecorded_ip},
    scaleway::lifecycle::create::CreatedServer,
};

/// The root volume a create response reported and how its family resolved.
pub(in crate::scaleway) enum CreatedRoot {
    /// The response reported a root volume whose storage family is known.
    Resolved {
        /// Identifier of the reported root volume.
        volume_id: String,
        /// API family that owns the root volume.
        family: StorageFamily,
    },
    /// The response reported a root volume whose storage family could not be
    /// resolved.
    Unresolved {
        /// Identifier of the reported root volume.
        volume_id: String,
        /// Why the family lookup could not decide.
        reason: String,
    },
    /// The response reported no root volume, or both volume APIs confirmed a
    /// reported root absent through identity-checked presence reads.
    Absent,
    /// The server was observed after the create response was lost, so its
    /// current attachment map is not create-time root evidence.
    Unverified,
}

/// Persists everything a create response reports, with the root already resolved.
///
/// This is the persistence half of create-time recording: it performs no
/// provider request, so the recording rules can be tested with an in-memory
/// ledger. The reported root identifier is stored as create-time evidence even
/// when its family is unresolved, so cleanup can recognize the root without
/// relying on attachment slot position.
///
/// # Parameters
///
/// - `server`: the create response being recorded.
/// - `zone`: the zone the ledger is scoped to.
/// - `root`: the reported root volume and its resolved family, or why it could not be resolved.
/// - `ledger`: the ledger to record into.
///
/// # Errors
///
/// Returns [`RecordCreateError::Persist`] when the single journal write fails,
/// after marking the outcome unknown, or
/// [`RecordCreateError::UnresolvedRootFamily`] when the root volume cannot be
/// placed under either API.
pub(in crate::scaleway) fn persist_created_server(
    server: &CreatedServer,
    zone: &str,
    root: CreatedRoot,
    ledger: &ResourceLedger,
) -> Result<(), RecordCreateError> {
    let mut entries = vec![(ResourceRef::server(&server.id, zone), Disposition::Owned)];
    let mut root_failure = None;
    let mut reported_root_id = None;
    match root {
        CreatedRoot::Resolved { volume_id, family } => {
            entries.push((
                ResourceRef::new(volume_kind(family), volume_id.as_str(), zone)
                    .with_storage_family(family),
                Disposition::Owned,
            ));
            reported_root_id = Some(volume_id);
        }
        CreatedRoot::Unresolved { volume_id, reason } => {
            reported_root_id = Some(volume_id.clone());
            root_failure = Some((volume_id, reason));
        }
        CreatedRoot::Absent | CreatedRoot::Unverified => {}
    }
    if let Some(ip) = server.public_ip.as_ref()
        && let Some(id) = ip.id.as_deref()
    {
        // The create requested a routed dynamic address, so a dynamic address
        // the response reports was allocated for this run. A statically
        // reported address is preserved exactly as classify_unrecorded would.
        let is_dynamic = ip.dynamic.unwrap_or(true);
        entries.push((
            ResourceRef::public_ip(id, zone, is_dynamic),
            classify_unrecorded_ip(is_dynamic, true),
        ));
    }
    ledger
        .record_creation_durable(entries, reported_root_id.as_deref())
        .map_err(|error| {
            // The marker keeps recovery looking for the tag; a failed second
            // write is a warning beside the primary failure.
            ledger.mark_outcome_unknown_tolerant();
            RecordCreateError::Persist(error)
        })?;
    root_failure.map_or(Ok(()), |(volume_id, reason)| {
        Err(RecordCreateError::UnresolvedRootFamily { volume_id, reason })
    })
}
