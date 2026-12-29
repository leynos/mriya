//! Independent expiry sweep for production Scaleway runs.
//!
//! The sweep discovers resources by their exact production run and expiry
//! tags, re-reads every candidate before acting, and hands one ledger per run
//! to the shared ownership-aware cleanup routine. It never widens a listing to
//! a project-wide delete: a resource is owned only when it carries the exact
//! production tag pair and a valid expired deadline, or is an implicit root or
//! dynamic address proven by its relationship to a tagged server.

use std::collections::BTreeMap;

use super::ScalewayBackend;
use crate::{
    cleanup::ResidualResource,
    ownership::{Disposition, ResourceRef},
};

mod discover;
mod fresh;
mod fresh_support;
mod group;

/// Explicit project and zones the production expiry sweep may inspect.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExpirySweepScope {
    /// Project every listing is scoped to.
    pub project_id: String,
    /// Zones the sweep may inspect, at least one.
    pub zones: Vec<String>,
}

impl ExpirySweepScope {
    /// Validates that the scope names a project and at least one zone.
    ///
    /// # Returns
    ///
    /// `Ok(())` when the scope is usable for discovery.
    ///
    /// # Errors
    ///
    /// Returns a message naming the missing configuration.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let scope = ExpirySweepScope {
    ///     project_id: String::from("project-1"),
    ///     zones: vec![String::from("fr-par-1")],
    /// };
    /// assert!(scope.validate().is_ok());
    /// ```
    pub fn validate(&self) -> Result<(), String> {
        if self.project_id.trim().is_empty() {
            return Err(String::from("production sweep requires a project id"));
        }
        if self.zones.iter().all(|zone| zone.trim().is_empty()) {
            return Err(String::from(
                "production sweep requires at least one configured zone",
            ));
        }
        Ok(())
    }

    /// Returns the usable zones after trimming and removing blanks.
    fn usable_zones(&self) -> Vec<String> {
        let mut zones: Vec<String> = self
            .zones
            .iter()
            .map(|zone| zone.trim().to_owned())
            .filter(|zone| !zone.is_empty())
            .collect();
        zones.sort();
        zones.dedup();
        zones
    }
}

/// What one production expiry sweep changed or could not settle.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ExpirySweepReport {
    /// Production run tags whose resources were handed to cleanup.
    pub swept_runs: Vec<String>,
    /// Owned resources whose absence was verified.
    pub removed: Vec<crate::ownership::ResourceRef>,
    /// Retained and borrowed resources verified detached.
    pub preserved: Vec<crate::ownership::ResourceRef>,
    /// Residual resources and causes that could not be settled.
    pub failures: Vec<ResidualResource>,
    /// Failures not attached to one resource, such as a listing failure.
    pub causes: Vec<String>,
    /// Non-fatal diagnostic notes, including a refused best-effort tag.
    pub warnings: Vec<String>,
}

impl ExpirySweepReport {
    /// Reports whether every expired resource it found was verified clean.
    ///
    /// # Returns
    ///
    /// `true` when there are no failures, causes, or warnings.
    #[must_use]
    pub const fn is_clean(&self) -> bool {
        self.failures.is_empty() && self.causes.is_empty() && self.warnings.is_empty()
    }

    /// Returns whether any residual resource or cause remains.
    ///
    /// # Returns
    ///
    /// `true` when at least one failure or cause remains.
    #[must_use]
    pub const fn has_residual(&self) -> bool {
        !self.failures.is_empty() || !self.causes.is_empty()
    }
}

/// Fresh state collected for one expired run before cleanup.
#[derive(Default)]
pub(super) struct FreshResources {
    /// Owned server identifiers.
    pub(super) servers: Vec<String>,
    /// Owned and preserved volume references.
    pub(super) volumes: Vec<(ResourceRef, Disposition)>,
    /// Owned dynamic public addresses.
    pub(super) ips: Vec<(ResourceRef, Disposition)>,
    /// Residual resources found while re-reading.
    pub(super) failures: Vec<ResidualResource>,
    /// Non-fatal notes found while re-reading or tagging.
    pub(super) warnings: Vec<String>,
}

impl FreshResources {
    /// Reports whether no resource remained to clean.
    pub(super) const fn is_empty(&self) -> bool {
        self.servers.is_empty() && self.volumes.is_empty() && self.ips.is_empty()
    }
}

/// Runs one production expiry sweep across `scope` at `now_epoch_secs`.
///
/// Expired resources are selected by exact production run and expiry tags
/// after the sweep grace, re-read, and passed to the shared cleanup routine
/// one run at a time. An individual run failure is recorded and the sweep
/// continues with the remaining runs. Validation failures and cleanup failures
/// appear in the returned report rather than as a separate error.
///
/// # Parameters
///
/// - `backend`: backend used for discovery, re-reads, tagging, and cleanup.
/// - `scope`: explicit project and zones the sweep may inspect.
/// - `now_epoch_secs`: current time as Unix epoch seconds.
///
/// # Returns
///
/// A report naming swept runs, verified removals, preserved resources, and any
/// residual failures, causes, or warnings.
///
/// # Examples
///
/// ```ignore
/// let report = sweep_expired_runs(&backend, &scope, unix_now).await;
/// assert!(!report.has_residual());
/// ```
pub async fn sweep_expired_runs(
    backend: &ScalewayBackend,
    scope: &ExpirySweepScope,
    now_epoch_secs: u64,
) -> ExpirySweepReport {
    let mut report = ExpirySweepReport::default();
    if let Err(error) = scope.validate() {
        report.causes.push(error);
        return report;
    }
    let project_id = scope.project_id.trim().to_owned();
    let mut groups: BTreeMap<(String, String), discover::RunGroup> = BTreeMap::new();
    for zone in scope.usable_zones() {
        let mut discovery = discover::ZoneDiscovery {
            backend,
            project_id: &project_id,
            zone: &zone,
            now_epoch_secs,
            groups: &mut groups,
            blocked: std::collections::BTreeSet::new(),
            report: &mut report,
        };
        discovery.run().await;
    }
    for ((_, zone), group) in groups {
        group::sweep_group(
            group::SweepTarget {
                backend,
                project_id: &project_id,
                zone: &zone,
                group,
            },
            &mut report,
        )
        .await;
    }
    report
}
