//! Supporting state for ownership-aware cleanup.
//!
//! These types keep the cleanup steps readable: one accumulator collects what
//! was verified and what remains, one set describes the volumes that must be
//! detached before a server can be deleted, and one enum reduces a volume to
//! the states cleanup decides on.

use std::{collections::HashMap, time::Instant};

use crate::{
    cleanup::{CleanupFailure, CleanupReport},
    ownership::{Disposition, ResourceKind, ResourceLedger, ResourceRef},
    scaleway::lifecycle::{models::VolumeModel, records::is_confirmed_owned},
};

/// How the detachment of preserved volumes ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DetachOutcome {
    /// Every preserved volume was detached and verified.
    Detached,
    /// The server disappeared before the patch, so none remain attached.
    ServerGone,
    /// At least one preserved volume may still be attached.
    Failed,
}

/// State of one recorded volume, reduced to what cleanup decides on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum VolumeState {
    /// The volume still exists and is attached to the named server.
    AttachedTo(String),
    /// The volume exists and is not attached to any server.
    Detached,
    /// A successful listing confirmed the volume is gone.
    Absent,
}

/// Collects cleanup's verified removals and its unverified residue.
#[derive(Debug)]
pub(super) struct CleanupAccumulator {
    /// Successfully verified outcome.
    pub(super) report: CleanupReport,
    /// Resources and causes that could not be verified.
    pub(super) failure: CleanupFailure,
    /// Project the ledger is scoped to.
    pub(super) project_id: String,
    /// Resources whose recovered allocation could not be recorded durably, so
    /// their teardown must not proceed.
    pub(super) blocked: Vec<ResourceRef>,
    /// Optional absolute deadline for starting new cleanup work.
    deadline: Option<Instant>,
}

impl CleanupAccumulator {
    /// Consumes the accumulator into a report or a failure carrying the
    /// partial report.
    ///
    /// Successful removals, preserved resources, and warnings gathered before
    /// a residual is reported stay visible beside the failure so callers such
    /// as the expiry sweep do not lose verified outcomes.
    pub(super) fn finish(mut self, warnings: Vec<String>) -> Result<CleanupReport, CleanupFailure> {
        self.report.warnings.extend(warnings);
        if self.failure.is_empty() {
            return Ok(self.report);
        }
        self.failure.report = self.report;
        Err(self.failure)
    }

    /// Creates an accumulator for `project_id`.
    pub(super) fn new(project_id: String) -> Self {
        Self {
            report: CleanupReport::default(),
            failure: CleanupFailure::new(),
            project_id,
            blocked: Vec::new(),
            deadline: None,
        }
    }

    /// Bounds cleanup cooperatively without abandoning in-flight work.
    ///
    /// Once the deadline passes, cleanup stops starting new provider calls and
    /// records the remaining resources as residual. A request already in
    /// flight is awaited to a bounded provider response instead of being
    /// dropped.
    pub(super) const fn set_deadline(&mut self, deadline: Option<Instant>) {
        self.deadline = deadline;
    }

    /// Reports whether the teardown budget has expired.
    #[must_use]
    pub(super) fn deadline_expired(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    /// Records a resource left unverified because the teardown budget expired.
    pub(super) fn budget_expired(&mut self, resource: ResourceRef) {
        self.add(
            resource,
            "teardown budget expired before this resource was verified",
        );
    }

    /// Prevents teardown of `resource` and reports it as a residual.
    ///
    /// A resource recovered by tag but not written to the journal must not be
    /// deleted: the delete would destroy an allocation whose identifier a
    /// later recovery could no longer find. Naming the blocked resource in the
    /// failure gives an operator its identifier and zone to act on.
    pub(super) fn block(&mut self, resource: ResourceRef, cause: impl Into<String>) {
        self.failure.add(resource.clone(), cause);
        self.blocked.push(resource);
    }

    /// Reports whether `resource` teardown is blocked.
    #[must_use]
    pub(super) fn is_blocked(&self, resource: &ResourceRef) -> bool {
        self.blocked
            .iter()
            .any(|blocked| blocked.matches(resource.kind(), resource.id()))
    }

    /// Records a verified removal.
    pub(super) fn removed(&mut self, resource: ResourceRef) { self.report.removed.push(resource); }

    /// Records a verified preserved resource.
    pub(super) fn preserved(&mut self, resource: ResourceRef) {
        self.report.preserved.push(resource);
    }

    /// Records a residual resource with its cause.
    pub(super) fn add(&mut self, resource: ResourceRef, cause: impl Into<String>) {
        self.failure.add(resource, cause);
    }

    /// Records a failure that is not attached to one resource.
    pub(super) fn add_cause(&mut self, cause: impl Into<String>) { self.failure.add_cause(cause); }
}

/// The volumes to detach before deleting a server, and where they live.
pub(super) struct DetachSet<'a> {
    /// The attachments the provider reported for the server.
    volumes: &'a HashMap<String, VolumeModel>,
    /// Zone the server lives in.
    pub(super) zone: &'a str,
    /// Ledger that confirms which attachments the run owns.
    pub(super) ledger: &'a ResourceLedger,
    /// Identifiers of the volumes to detach.
    pub(super) volume_ids: Vec<String>,
}

impl<'a> DetachSet<'a> {
    /// Builds the set of volumes that must survive the server.
    pub(super) fn for_volumes(
        volumes: &'a HashMap<String, VolumeModel>,
        ledger: &'a ResourceLedger,
        zone: &'a str,
    ) -> Self {
        Self {
            volumes,
            zone,
            ledger,
            volume_ids: volumes_to_preserve(volumes, ledger, zone),
        }
    }

    /// Returns the attached volumes named by this set.
    pub(super) fn attached_volumes(&self) -> impl Iterator<Item = &'a VolumeModel> + '_ {
        self.volumes
            .values()
            .filter(|volume| self.volume_ids.iter().any(|id| id == &volume.id))
    }
}

/// Returns the identifiers of the volumes the run must not delete.
///
/// Owned volumes are transient and are deleted after the server; everything
/// else — retained caches and attachments the ledger never recorded — is
/// detached first and preserved.
fn volumes_to_preserve(
    volumes: &HashMap<String, VolumeModel>,
    ledger: &ResourceLedger,
    zone: &str,
) -> Vec<String> {
    volumes
        .values()
        .filter(|volume| !is_confirmed_owned(ledger, volume, zone))
        .map(|volume| volume.id.clone())
        .collect()
}

/// Returns the identifiers of the owned resources of `kind` in `ledger`.
pub(super) fn owned_ids(ledger: &ResourceLedger, kind: ResourceKind) -> Vec<ResourceRef> {
    ledger
        .entries_with(Disposition::Owned)
        .into_iter()
        .filter(|entry| entry.resource.kind() == kind)
        .map(|entry| entry.resource)
        .collect()
}
