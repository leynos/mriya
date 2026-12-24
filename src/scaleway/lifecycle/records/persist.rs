//! Persistence half of create-time recording.
//!
//! Persistence performs no provider request and is split in two phases. The
//! first write records the server, its public address, and the root identifier
//! the create response reported, before any provider lookup awaits; a
//! recovered unreadable response with no usable root records the
//! unproven-root marker in that same write instead. The second records the
//! root under its resolved storage family or reports it unresolved. Keeping the
//! writes separate means cancelling a family lookup can never discard the
//! create's original root evidence or leave its deletion unprotected.

use super::{RecordCreateError, volume_kind};
use crate::{
    ownership::{
        Disposition,
        LedgerError,
        ResourceLedger,
        ResourceRef,
        StorageFamily,
        classify_unrecorded_ip,
    },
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

/// Persists the server, its public address, and the create-reported root ID.
///
/// This is the first write after the create response arrives, before any
/// provider lookup that resolves the root's storage family can yield. While it
/// awaits, the reported root identifier is already durable evidence, so a
/// cancellation or crash cannot make cleanup mistake a replacement root for
/// the original allocation.
///
/// # Parameters
///
/// - `server`: the create response being recorded.
/// - `zone`: the zone the ledger is scoped to.
/// - `ledger`: the ledger to record into.
///
/// # Errors
///
/// Returns [`RecordCreateError::Persist`] when the journal write fails, after
/// marking the outcome unknown.
pub(in crate::scaleway) fn persist_created_server(
    server: &CreatedServer,
    zone: &str,
    ledger: &ResourceLedger,
) -> Result<(), RecordCreateError> {
    let entries = created_entries(server, zone);
    let reported_root_id = server.reported_root_volume().map(|volume| volume.id);
    record_entries(ledger, entries, reported_root_id.as_deref())
}

/// Persists a server recovered from an unreadable create response.
///
/// A recovered response that reported a usable root volume records that
/// identifier as create-time evidence, as [`persist_created_server`] does. When
/// it reported no usable root volume, the server and the unproven-root marker
/// are written in one snapshot before any teardown read awaits: a cancellation
/// or crash cannot leave the server recorded without the marker that keeps
/// cleanup from deleting the only route to an unidentified root.
///
/// # Errors
///
/// Returns [`RecordCreateError::Persist`] when the journal write fails, after
/// marking the outcome unknown.
pub(in crate::scaleway) fn persist_recovered_server(
    server: &CreatedServer,
    zone: &str,
    ledger: &ResourceLedger,
) -> Result<(), RecordCreateError> {
    let entries = created_entries(server, zone);
    if let Some(root) = server.reported_root_volume() {
        record_entries(ledger, entries, Some(root.id.as_str()))
    } else {
        map_persist_result(ledger, ledger.record_unproven_creation_durable(entries))
    }
}

/// Records the resolved root volume, or reports why its family is unresolved.
///
/// The second write runs after the family lookup returns. A resolved root is
/// recorded as owned under its family; an unresolved root keeps its identifier
/// durable and returns [`RecordCreateError::UnresolvedRootFamily`] so the
/// caller leaves the allocation unknown. An absent or unverified root needs no
/// further write, and a confirmed absence keeps the reported identifier the
/// first write stored.
///
/// # Errors
///
/// Returns [`RecordCreateError::Persist`] when the journal write fails, after
/// marking the outcome unknown, or
/// [`RecordCreateError::UnresolvedRootFamily`] when the root volume cannot be
/// placed under either API.
pub(in crate::scaleway) fn record_created_root(
    root: CreatedRoot,
    zone: &str,
    ledger: &ResourceLedger,
) -> Result<(), RecordCreateError> {
    match root {
        CreatedRoot::Resolved { volume_id, family } => {
            let resource = ResourceRef::new(volume_kind(family), volume_id.as_str(), zone)
                .with_storage_family(family);
            record_entries(
                ledger,
                vec![(resource, Disposition::Owned)],
                Some(volume_id.as_str()),
            )
        }
        CreatedRoot::Unresolved { volume_id, reason } => {
            if ledger.reported_root_id().as_deref() != Some(volume_id.as_str()) {
                record_entries(ledger, Vec::new(), Some(volume_id.as_str()))?;
            }
            Err(RecordCreateError::UnresolvedRootFamily { volume_id, reason })
        }
        CreatedRoot::Absent | CreatedRoot::Unverified => Ok(()),
    }
}

/// Builds the server and public-address entries a create response reports.
fn created_entries(server: &CreatedServer, zone: &str) -> Vec<(ResourceRef, Disposition)> {
    let mut entries = vec![(ResourceRef::server(&server.id, zone), Disposition::Owned)];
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
    entries
}

/// Writes `entries` and `reported_root_id` to the durable journal.
///
/// A failure is reported after marking the outcome unknown, so the journal
/// keeps the tag recoverable; the failed unknown-outcome write is a tolerant
/// warning beside the primary failure.
fn record_entries(
    ledger: &ResourceLedger,
    entries: Vec<(ResourceRef, Disposition)>,
    reported_root_id: Option<&str>,
) -> Result<(), RecordCreateError> {
    map_persist_result(
        ledger,
        ledger.record_creation_durable(entries, reported_root_id),
    )
}

/// Maps a ledger write failure to [`RecordCreateError::Persist`] while keeping
/// the unknown-outcome marker set for cleanup and recovery.
fn map_persist_result(
    ledger: &ResourceLedger,
    result: Result<(), LedgerError>,
) -> Result<(), RecordCreateError> {
    result.map_err(|error| {
        ledger.mark_outcome_unknown_tolerant();
        RecordCreateError::Persist(error)
    })
}
