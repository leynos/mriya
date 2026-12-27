//! Persistence half of create-time recording.
//!
//! Persistence performs no provider request and is split in two phases. The
//! first write records the server, its public address, and the root identifier
//! the create response reported, before any provider lookup awaits. A response
//! with no usable root volume records the server and the unproven-root marker
//! in that same write instead: an omitted root is not evidence that no root
//! exists, so deleting the server later could lose the only route to it. The
//! second records the root under its resolved storage family or reports it
//! unresolved. Keeping the writes separate means cancelling a family lookup can
//! never discard the create's original root evidence or leave its deletion
//! unprotected.

use super::{RecordCreateError, volume_kind};
use crate::{
    ownership::{
        CreateGuards,
        Disposition,
        LedgerError,
        ResourceLedger,
        ResourceRef,
        StorageFamily,
        UnaccountedPublicAddress,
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
    /// Both volume APIs confirmed a reported root absent through
    /// identity-checked presence reads.
    Absent,
    /// No create-time root was established: the response omitted its root or
    /// the server was recovered by tag after the response was lost.
    Unproven {
        /// Why the create-time root could not be proven.
        reason: String,
    },
}

/// Persists the server, its public address, and the create-reported root ID.
///
/// This is the first write after the create response arrives, before any
/// provider lookup that resolves the root's storage family can yield. While it
/// awaits, the reported root identifier is already durable evidence, so a
/// cancellation or crash cannot make cleanup mistake a replacement root for
/// the original allocation. When the response reported no usable root volume,
/// the server and the unproven-root marker are written in one snapshot so the
/// server cannot later be deleted without a route to that root. A reported
/// public address without a usable identifier or verifiable type sets the
/// address-uncertainty guard in that same snapshot.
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
    persist_server_entries(server, zone, ledger)
}

/// Persists a server recovered from an unreadable create response.
///
/// A recovered response that reported a usable root volume records that
/// identifier as create-time evidence, as [`persist_created_server`] does. When
/// it reported no usable root volume, the server and the unproven-root marker
/// are written in one snapshot before any teardown read awaits: a cancellation
/// or crash cannot leave the server recorded without the marker that keeps
/// cleanup from deleting the only route to an unidentified root. The
/// address-uncertainty guard is written in the same snapshot for the same
/// reason.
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
    persist_server_entries(server, zone, ledger)
}

/// Records the server entries with the reported root, or marks the root
/// unproven when the response supplied no usable root volume.
fn persist_server_entries(
    server: &CreatedServer,
    zone: &str,
    ledger: &ResourceLedger,
) -> Result<(), RecordCreateError> {
    let (entries, unaccounted_public_addresses) = created_entries(server, zone);
    let root = server.reported_root_volume();
    let reported_root_id = root.as_ref().map(|volume| volume.id.as_str());
    let guards = CreateGuards {
        root_unproven: reported_root_id.is_none(),
        unaccounted_public_addresses,
    };
    map_persist_result(
        ledger,
        ledger.record_creation_with_guards_durable(entries, reported_root_id, guards),
    )
}

/// Records the resolved root volume, or reports why its family is unresolved.
///
/// The second write runs after the family lookup returns. A resolved root is
/// recorded as owned under its family; an unresolved root keeps its identifier
/// durable and returns [`RecordCreateError::UnresolvedRootFamily`] so the
/// caller leaves the allocation unknown. A confirmed absence needs no further
/// write and keeps the reported identifier the first write stored. An unproven
/// root ensures the marker is durable and returns
/// [`RecordCreateError::UnprovenRoot`], so the create cannot return a handle or
/// delete a server whose root is still unidentified.
///
/// # Errors
///
/// Returns [`RecordCreateError::Persist`] when the journal write fails, after
/// marking the outcome unknown,
/// [`RecordCreateError::UnresolvedRootFamily`] when the root volume cannot be
/// placed under either API, or [`RecordCreateError::UnprovenRoot`] when the
/// create supplied no provable root identifier.
pub(in crate::scaleway) fn record_created_root(
    root: CreatedRoot,
    zone: &str,
    ledger: &ResourceLedger,
) -> Result<(), RecordCreateError> {
    match root {
        CreatedRoot::Resolved { volume_id, family } => {
            record_resolved_root(&volume_id, family, zone, ledger)
        }
        CreatedRoot::Unresolved { volume_id, reason } => {
            record_unresolved_root(&volume_id, reason, ledger)
        }
        CreatedRoot::Unproven { reason } => record_unproven_root(reason, ledger),
        CreatedRoot::Absent => Ok(()),
    }
}

/// Records a resolved root under its storage family.
fn record_resolved_root(
    volume_id: &str,
    family: StorageFamily,
    zone: &str,
    ledger: &ResourceLedger,
) -> Result<(), RecordCreateError> {
    // A recovered production server starts with the unproven-root guard because
    // no create body supplied a root identifier. Once the tagged-server
    // re-read proves the relationship, record that verified identifier and
    // clear the guard before the owned volume entry and server deletion.
    if ledger.has_unproven_root() {
        ledger.resolve_unproven_root(volume_id).map_err(|error| {
            RecordCreateError::Persist(LedgerError::Persist {
                message: error.message,
            })
        })?;
    }
    let resource =
        ResourceRef::new(volume_kind(family), volume_id, zone).with_storage_family(family);
    record_entries(
        ledger,
        vec![(resource, Disposition::Owned)],
        Some(volume_id),
    )
}

/// Keeps an unresolved root's identifier durable and reports the unresolved
/// family.
fn record_unresolved_root(
    volume_id: &str,
    reason: String,
    ledger: &ResourceLedger,
) -> Result<(), RecordCreateError> {
    if ledger.reported_root_id().as_deref() != Some(volume_id) {
        record_entries(ledger, Vec::new(), Some(volume_id))?;
    }
    Err(RecordCreateError::UnresolvedRootFamily {
        volume_id: volume_id.to_owned(),
        reason,
    })
}

/// Ensures the unproven-root marker is durable and rejects the create.
fn record_unproven_root(reason: String, ledger: &ResourceLedger) -> Result<(), RecordCreateError> {
    if !ledger.has_unproven_root() {
        ledger.mark_root_unproven().map_err(|error| {
            RecordCreateError::Persist(LedgerError::Persist {
                message: error.message,
            })
        })?;
    }
    Err(RecordCreateError::UnprovenRoot { reason })
}

/// Builds the server and every public-address entry a create response reports.
///
/// Both the list and legacy single-address fields are consulted, so an
/// allocation reported only in the list is durable before a post-create
/// failure can delete the server directly and leave the address behind. A
/// repeated identifier is reconciled before ownership is assigned: the entry
/// is owned only when every report proves the address dynamic, so a missing or
/// conflicting type keeps the address borrowed and unaccounted rather than
/// letting one field's order decide. An unknown allocation type is never
/// treated as owned: the entry is recorded as borrowed and returned as
/// unaccounted, so cleanup keeps the server and the outcome unresolved instead
/// of releasing a possibly borrowed address. Every unaccounted address is
/// returned so the guard clears only after all of them are resolved.
fn created_entries(
    server: &CreatedServer,
    zone: &str,
) -> (
    Vec<(ResourceRef, Disposition)>,
    Vec<UnaccountedPublicAddress>,
) {
    let mut entries = vec![(ResourceRef::server(&server.id, zone), Disposition::Owned)];
    for ip in server.reconciled_public_ips() {
        // The create requested a routed dynamic address, so a dynamic address
        // the response proves was allocated for this run. A statically
        // reported or unproven address is preserved exactly as
        // classify_unrecorded would; an unproven one also becomes unaccounted.
        let is_dynamic = ip.dynamic == Some(true);
        entries.push((
            ResourceRef::public_ip(ip.id, zone, is_dynamic),
            classify_unrecorded_ip(is_dynamic, true),
        ));
    }
    (entries, server.unaccounted_public_addresses())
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
