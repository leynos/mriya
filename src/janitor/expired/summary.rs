//! Summary reporting for one expiry sweep.
//!
//! The sweep counts what it matched, deleted and skipped, then either reports
//! a clean result or turns every remaining resource into one
//! [`JanitorError::NotClean`] failure.

use super::super::{Janitor, JanitorError, SweepSummary};
use crate::sync::CommandRunner;

/// Counts one sweep reports, before deciding whether it is clean.
pub(super) struct SweepCounts {
    /// Servers the sweep matched.
    pub(super) matched_servers: usize,
    /// Servers deleted.
    pub(super) deleted_servers: usize,
    /// Servers skipped after a failure.
    pub(super) skipped_servers: usize,
    /// Volumes the reclamation policy selected.
    pub(super) matched_volumes: usize,
    /// Volumes actually deleted.
    pub(super) deleted_volumes: usize,
}

/// Resources a sweep could not clear.
pub(super) struct SweepRemainder {
    /// Expired servers still listed.
    pub(super) servers: Vec<String>,
    /// Root or orphan volumes still listed.
    pub(super) roots: Vec<String>,
    /// Per-server failures.
    pub(super) failures: Vec<String>,
}

impl<R: CommandRunner> Janitor<R> {
    /// Records a clean sweep, or reports every resource that remains.
    pub(super) fn finish_sweep(
        counts: &SweepCounts,
        remainder: SweepRemainder,
    ) -> Result<SweepSummary, JanitorError> {
        let no_resources = remainder.servers.is_empty() && remainder.roots.is_empty();
        if no_resources && remainder.failures.is_empty() {
            return Ok(SweepSummary {
                matched_servers: counts.matched_servers,
                deleted_servers: counts.deleted_servers,
                deleted_volumes: counts.deleted_volumes,
                matched_volumes: counts.matched_volumes,
                skipped_servers: counts.skipped_servers,
                dry_run: false,
            });
        }

        let failures = if remainder.failures.is_empty() {
            String::from("none")
        } else {
            remainder.failures.join("; ")
        };
        let message = format!(
            concat!(
                "servers remaining: {:?}; root volumes remaining: {:?}; ",
                "per-server failures: {failures}"
            ),
            remainder.servers,
            remainder.roots,
            failures = failures
        );
        let mut resource_ids = remainder.servers;
        resource_ids.extend(remainder.roots);
        resource_ids.extend(remainder.failures);
        Err(JanitorError::NotClean {
            resource_ids,
            message,
        })
    }
}
