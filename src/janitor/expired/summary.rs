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

/// One sweep failure or residual, with its identifier kept apart from its
/// diagnostic text.
///
/// `JanitorError::NotClean.resource_ids` is read as a list of provider
/// identifiers, so diagnostics never go into it. A failure whose identifier is
/// unknown still fails the sweep with `resource = None`.
#[derive(Clone)]
pub(super) struct SweepFailure {
    /// Identifier of the resource concerned, when it is known.
    pub(super) resource: Option<String>,
    /// Human-readable diagnostic shown in the error message.
    pub(super) message: String,
}

/// Resources a sweep could not clear.
pub(super) struct SweepRemainder {
    /// Expired servers still listed.
    pub(super) servers: Vec<String>,
    /// Root or orphan volumes still listed, one entry per volume.
    pub(super) roots: Vec<SweepFailure>,
    /// Per-server failures.
    pub(super) failures: Vec<SweepFailure>,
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

        let root_messages = remainder
            .roots
            .iter()
            .map(|root| root.message.clone())
            .collect::<Vec<_>>();
        let failures = if remainder.failures.is_empty() {
            String::from("none")
        } else {
            remainder
                .failures
                .iter()
                .map(|failure| failure.message.clone())
                .collect::<Vec<_>>()
                .join("; ")
        };
        let message = format!(
            concat!(
                "servers remaining: {:?}; root volumes remaining: {:?}; ",
                "per-server failures: {failures}"
            ),
            remainder.servers,
            root_messages,
            failures = failures
        );
        let mut resource_ids = remainder.servers;
        resource_ids.extend(
            remainder
                .roots
                .iter()
                .filter_map(|root| root.resource.clone()),
        );
        resource_ids.extend(
            remainder
                .failures
                .iter()
                .filter_map(|failure| failure.resource.clone()),
        );
        resource_ids.sort();
        resource_ids.dedup();
        Err(JanitorError::NotClean {
            resource_ids,
            message,
        })
    }
}

#[cfg(test)]
mod tests {
    //! Sweep summary classification and identifier separation.

    use super::{Janitor, JanitorError, SweepCounts, SweepFailure, SweepRemainder};
    use crate::sync::ProcessCommandRunner;

    /// Counts with one matched and deleted server.
    fn counts() -> SweepCounts {
        SweepCounts {
            matched_servers: 1,
            deleted_servers: 1,
            skipped_servers: 0,
            matched_volumes: 1,
            deleted_volumes: 1,
        }
    }

    /// A failure entry carrying a diagnostic but no resource identifier.
    fn unidentified_failure() -> SweepFailure {
        SweepFailure {
            resource: None,
            message: String::from("could not read attached volumes: provider refused"),
        }
    }

    /// A failure entry carrying both an identifier and its diagnostic.
    fn identified_failure() -> SweepFailure {
        SweepFailure {
            resource: Some(String::from("srv-1@fr-par-1")),
            message: String::from("srv-1@fr-par-1: could not read attached volumes"),
        }
    }

    #[test]
    fn a_clean_sweep_returns_the_counts() {
        let summary = Janitor::<ProcessCommandRunner>::finish_sweep(
            &counts(),
            SweepRemainder {
                servers: Vec::new(),
                roots: Vec::new(),
                failures: Vec::new(),
            },
        )
        .expect("a clean sweep should report counts");

        assert_eq!(summary.matched_servers, 1);
        assert_eq!(summary.deleted_servers, 1);
        assert_eq!(summary.matched_volumes, 1);
        assert_eq!(summary.deleted_volumes, 1);
        assert!(!summary.dry_run);
    }

    #[test]
    fn a_failure_without_an_identifier_still_fails_without_diagnostics_as_ids() {
        let err = Janitor::<ProcessCommandRunner>::finish_sweep(
            &counts(),
            SweepRemainder {
                servers: Vec::new(),
                roots: Vec::new(),
                failures: vec![unidentified_failure()],
            },
        )
        .expect_err("a failure must fail the sweep");

        let JanitorError::NotClean {
            resource_ids,
            message,
        } = err
        else {
            panic!("expected NotClean, got {err:?}");
        };
        assert!(
            resource_ids.is_empty(),
            "a failure with no identifier must not put diagnostics into resource_ids: {resource_ids:?}"
        );
        assert!(
            message.contains("could not read attached volumes"),
            "the diagnostic belongs in the message: {message}"
        );
    }

    #[test]
    fn identifiers_and_diagnostics_are_kept_apart() {
        let err = Janitor::<ProcessCommandRunner>::finish_sweep(
            &counts(),
            SweepRemainder {
                servers: vec![String::from("srv-2@fr-par-1")],
                roots: vec![SweepFailure {
                    resource: Some(String::from("vol-root@fr-par-1")),
                    message: String::from("vol-root@fr-par-1 (run run-1)"),
                }],
                failures: vec![identified_failure(), unidentified_failure()],
            },
        )
        .expect_err("residual resources must fail the sweep");

        let JanitorError::NotClean {
            resource_ids,
            message,
        } = err
        else {
            panic!("expected NotClean, got {err:?}");
        };
        assert_eq!(
            resource_ids,
            vec![
                String::from("srv-1@fr-par-1"),
                String::from("srv-2@fr-par-1"),
                String::from("vol-root@fr-par-1"),
            ],
            "resource_ids must contain only resource identifiers"
        );
        assert!(
            message.contains("could not read attached volumes"),
            "diagnostics must stay in the message: {message}"
        );
    }
}
