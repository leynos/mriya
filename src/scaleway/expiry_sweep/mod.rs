//! Independent expiry sweep for production Scaleway runs.
//!
//! The sweep discovers resources by their exact production run and expiry
//! tags, re-reads every candidate before acting, and hands one ledger per run
//! to the shared ownership-aware cleanup routine. It never widens a listing to
//! a project-wide delete: a resource is owned only when it carries the exact
//! production tag pair and a valid expired deadline, or is an implicit root or
//! dynamic address proven by its relationship to a tagged server.
//!
//! Decision rules and candidate grouping live in `rules.rs`, which has no
//! concrete backend dependency. Provider access goes through the
//! [`port::SweepProvider`] trait; the adapter implementation for
//! `ScalewayBackend` lives in `port.rs`, and tests supply an in-memory fake.

use crate::{
    cleanup::ResidualResource,
    ownership::{Disposition, ResourceRef},
};

mod discover;
#[cfg(test)]
mod fake;
mod fresh;
mod fresh_support;
mod group;
mod port;
mod rules;

pub(in crate::scaleway) use port::SweepProvider;
use rules::DiscoveryGroups;
pub use rules::ExpirySweepScope;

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
/// - `provider`: provider port used for discovery, re-reads, tagging, and cleanup.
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
pub(in crate::scaleway) async fn sweep_expired_runs<P: SweepProvider>(
    provider: &P,
    scope: &ExpirySweepScope,
    now_epoch_secs: u64,
) -> ExpirySweepReport {
    let mut report = ExpirySweepReport::default();
    if let Err(error) = scope.validate() {
        report.causes.push(error);
        return report;
    }
    let project_id = scope.project_id.trim().to_owned();
    let mut groups = DiscoveryGroups::default();
    for zone in scope.usable_zones() {
        let mut discovery = discover::ZoneDiscovery {
            provider,
            project_id: &project_id,
            zone: &zone,
            now_epoch_secs,
            groups: &mut groups,
            report: &mut report,
        };
        discovery.run().await;
    }
    for ((_, zone), group) in groups.into_groups() {
        group::sweep_group(
            group::SweepTarget {
                provider,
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

#[cfg(test)]
#[path = "rules_tests.rs"]
mod rules_tests;
