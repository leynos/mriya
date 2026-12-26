//! Resolution of the create-reported root volume before server deletion.
//!
//! A create response records the identifier of the root volume it reported as
//! create-time evidence. Cleanup may run with that identifier recorded but no
//! verified per-family volume entry: the family lookup failed during create,
//! or the entry was lost. This step asks both APIs through identity- and
//! scope-checked presence reads and reports the intended durable mutation as
//! a typed outcome. The caller performs that write, marks an unresolved
//! allocation unknown, and blocks server deletion so cleanup cannot settle an
//! unverified root.

use std::future::Future;

use super::CleanupProvider;
use crate::{
    ownership::{ResourceLedger, StorageFamily},
    scaleway::{ScalewayBackendError, lifecycle::resolve_family_or_absence},
};

/// Outcome of settling a create-reported root volume.
///
/// The caller maps each outcome explicitly: an owned root must be recorded
/// durably before server deletion, and an unresolved root keeps owned servers
/// undeleted.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum ReportedRoot {
    /// The root is already recorded durably, confirmed absent, or was never
    /// reported.
    Settled,
    /// The root's storage family resolved and its owned entry must be written.
    Owned {
        /// Identifier of the reported root volume.
        volume_id: String,
        /// API family that owns the volume.
        family: StorageFamily,
    },
    /// Both APIs confirmed the reported root absent.
    Absent,
    /// The root could not be resolved; owned servers must stay undeleted.
    Unresolved {
        /// Diagnostic naming the unresolved root and its cause.
        cause: String,
    },
}

/// Settles the create-reported root volume, reporting the durable mutation
/// the caller must make.
///
/// Returns [`ReportedRoot::Settled`] when the reported root is already
/// recorded durably, no root was reported, or both APIs confirmed it absent.
/// Returns [`ReportedRoot::Owned`] with the resolved family so the caller can
/// write the owned entry through [`ResourceLedger::record_durable`]. Returns
/// [`ReportedRoot::Unresolved`] when a recovered create marked its root
/// unproven, either presence read failed, the overlapping representations
/// contradict each other, or the root's identifier was not durably recorded;
/// the caller must then mark the allocation unknown and block owned-server
/// deletion.
pub(super) async fn settle_reported_root<P: CleanupProvider>(
    provider: &P,
    ledger: &ResourceLedger,
) -> ReportedRoot {
    settle_root(ledger, move |root_id, zone, project_id| async move {
        resolve_family_or_absence(provider, &root_id, &zone, &project_id).await
    })
    .await
}

/// Classifies a reported root using `resolve` for its storage family.
///
/// Split from [`settle_reported_root`] so each outcome can be tested without a
/// provider. An unproven root blocks before any lookup: deleting the server
/// would lose the only route to a volume whose identity this run never
/// learned. The lookup runs only when a reported identifier exists and no
/// durable volume entry already names it.
async fn settle_root<F, Fut>(ledger: &ResourceLedger, resolve: F) -> ReportedRoot
where
    F: FnOnce(String, String, String) -> Fut,
    Fut: Future<Output = Result<Option<StorageFamily>, ScalewayBackendError>>,
{
    if ledger.has_unproven_root() {
        return ReportedRoot::Unresolved {
            cause: String::from(
                "the create-time root volume could not be proven, so owned servers are kept \
                 undeleted while their attachment route remains for recovery",
            ),
        };
    }
    let Some(root_id) = ledger.reported_root_id() else {
        return ReportedRoot::Settled;
    };
    if ledger.durable_volume(&root_id).is_some() {
        return ReportedRoot::Settled;
    }
    let scope = ledger.scope();
    match resolve(root_id.clone(), scope.zone, scope.project_id).await {
        Ok(Some(family)) => ReportedRoot::Owned {
            volume_id: root_id,
            family,
        },
        Ok(None) => ReportedRoot::Absent,
        Err(error) => ReportedRoot::Unresolved {
            cause: format!(
                "reported root volume {root_id} storage family could not be resolved: {error}"
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for reported-root settlement and its caller's mapping.
    //!
    //! Each outcome is asserted against the ledger and accumulator so an
    //! unresolved root cannot silently allow server deletion.

    use std::sync::Arc;

    use super::{ReportedRoot, settle_root};
    use crate::{
        ownership::{
            AllocationScope,
            Disposition,
            JournalRef,
            LedgerPersistError,
            LedgerSink,
            LedgerSnapshot,
            ResourceKind,
            ResourceLedger,
            ResourceRef,
            StorageFamily,
        },
        scaleway::{
            ScalewayBackendError,
            cleanup::apply_reported_root,
            cleanup_support::CleanupAccumulator,
        },
    };

    /// A sink whose writes always fail.
    #[derive(Debug)]
    struct FailingSink;

    impl LedgerSink for FailingSink {
        fn persist(&self, _snapshot: &LedgerSnapshot) -> Result<(), LedgerPersistError> {
            Err(LedgerPersistError::new("disk full"))
        }

        fn location(&self) -> Option<JournalRef> { None }
    }

    /// Returns an in-memory ledger with `root` recorded as create-time
    /// evidence.
    fn ledger_with_root(root: Option<&str>) -> ResourceLedger {
        let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
        ledger
            .record_creation_durable(
                vec![(ResourceRef::server("srv-1", "zone"), Disposition::Owned)],
                root,
            )
            .expect("the in-memory ledger persists");
        ledger
    }

    #[tokio::test]
    async fn no_reported_root_is_settled_without_a_lookup() {
        let ledger = ledger_with_root(None);
        let mut called = false;
        let outcome = settle_root(&ledger, |_id, _zone, _project| {
            called = true;
            std::future::ready(Ok::<_, ScalewayBackendError>(None))
        })
        .await;

        assert_eq!(outcome, ReportedRoot::Settled);
        assert!(!called, "no lookup may run without a reported root");
        assert!(ledger.durable_volume("root").is_none());
    }

    #[tokio::test]
    async fn a_durably_recorded_root_is_settled_without_a_lookup() {
        let ledger = ledger_with_root(Some("root"));
        ledger
            .record_durable(
                ResourceRef::instance_volume("root", "zone"),
                Disposition::Owned,
            )
            .expect("the in-memory ledger persists");

        let mut called = false;
        let outcome = settle_root(&ledger, |_id, _zone, _project| {
            called = true;
            std::future::ready(Ok::<_, ScalewayBackendError>(None))
        })
        .await;

        assert_eq!(outcome, ReportedRoot::Settled);
        assert!(!called, "a durable root must not be resolved again");
        assert!(ledger.durable_volume("root").is_some());
    }

    #[tokio::test]
    async fn a_memory_only_root_record_is_not_durable_evidence() {
        let ledger =
            ResourceLedger::with_sink(AllocationScope::new("zone", "proj"), Arc::new(FailingSink));
        assert!(
            ledger
                .record_creation_durable(Vec::new(), Some("root"))
                .is_err(),
            "the failing sink must refuse the root evidence"
        );
        assert!(ledger.find(ResourceKind::InstanceVolume, "root").is_none());

        let outcome = settle_root(&ledger, |_id, _zone, _project| async {
            Ok::<_, ScalewayBackendError>(Some(StorageFamily::Block))
        })
        .await;

        assert_eq!(
            outcome,
            ReportedRoot::Owned {
                volume_id: String::from("root"),
                family: StorageFamily::Block,
            },
            "an unwritable create record must be resolved again"
        );
    }

    #[tokio::test]
    async fn an_unproven_root_blocks_servers_without_a_lookup() {
        let ledger = ledger_with_root(None);
        ledger
            .mark_root_unproven()
            .expect("the in-memory ledger persists");

        let mut called = false;
        let outcome = settle_root(&ledger, |_id, _zone, _project| {
            called = true;
            std::future::ready(Ok::<_, ScalewayBackendError>(None))
        })
        .await;
        let ReportedRoot::Unresolved { cause } = &outcome else {
            panic!("expected an unresolved root, got {outcome:?}");
        };
        let expected = cause.clone();
        assert!(
            !called && expected.contains("could not be proven"),
            "an unproven root must block before any lookup: {expected}"
        );

        let mut acc = CleanupAccumulator::new(String::from("proj"));
        let allowed = apply_reported_root(&ledger, &mut acc, outcome);

        assert!(
            !allowed && ledger.has_unknown_outcome() && ledger.has_unproven_root(),
            "an unproven root must block server deletion and stay recorded"
        );
        assert!(acc.failure.causes.iter().any(|item| item == &expected));
    }

    #[tokio::test]
    async fn a_resolved_family_is_owned_and_recorded_durably() {
        let ledger = ledger_with_root(Some("root"));
        let outcome = settle_root(&ledger, |_id, _zone, _project| async {
            Ok::<_, ScalewayBackendError>(Some(StorageFamily::Block))
        })
        .await;
        assert_eq!(
            outcome,
            ReportedRoot::Owned {
                volume_id: String::from("root"),
                family: StorageFamily::Block,
            }
        );

        let mut acc = CleanupAccumulator::new(String::from("proj"));
        let allowed = apply_reported_root(&ledger, &mut acc, outcome);

        assert!(allowed, "a recorded root allows server deletion");
        assert_eq!(
            ledger
                .find(ResourceKind::BlockVolume, "root")
                .map(|entry| entry.disposition),
            Some(Disposition::Owned)
        );
        assert!(ledger.durable_volume("root").is_some());
        assert!(acc.failure.causes.is_empty(), "{:?}", acc.failure.causes);
        assert!(
            acc.failure.residual.is_empty(),
            "{:?}",
            acc.failure.residual
        );
    }

    #[tokio::test]
    async fn confirmed_absence_settles_without_recording_a_volume() {
        let ledger = ledger_with_root(Some("root"));
        let outcome = settle_root(&ledger, |_id, _zone, _project| async {
            Ok::<_, ScalewayBackendError>(None)
        })
        .await;
        assert_eq!(outcome, ReportedRoot::Absent);

        let mut acc = CleanupAccumulator::new(String::from("proj"));
        let allowed = apply_reported_root(&ledger, &mut acc, outcome);

        assert!(allowed);
        assert!(ledger.find(ResourceKind::InstanceVolume, "root").is_none());
        assert!(ledger.find(ResourceKind::BlockVolume, "root").is_none());
        assert!(!ledger.has_unknown_outcome());
    }

    #[tokio::test]
    async fn a_failed_lookup_is_unresolved_and_blocks_servers() {
        let ledger = ledger_with_root(Some("root"));
        let outcome = settle_root(&ledger, |_id, _zone, _project| async {
            Err(ScalewayBackendError::AccessDenied {
                operation: String::from("get_server_for_teardown"),
                status: 403,
                message: String::from("denied"),
            })
        })
        .await;
        let ReportedRoot::Unresolved { cause } = &outcome else {
            panic!("expected an unresolved root, got {outcome:?}");
        };
        let expected = cause.clone();
        assert!(
            expected.contains("reported root volume root")
                && expected.contains("could not be resolved"),
            "{expected}"
        );

        let mut acc = CleanupAccumulator::new(String::from("proj"));
        let allowed = apply_reported_root(&ledger, &mut acc, outcome);

        assert!(!allowed, "an unresolved root must block server deletion");
        assert!(ledger.has_unknown_outcome());
        assert!(acc.failure.causes.iter().any(|item| item == &expected));
    }

    #[tokio::test]
    async fn a_failed_root_record_is_unresolved_and_blocks_servers() {
        let ledger =
            ResourceLedger::with_sink(AllocationScope::new("zone", "proj"), Arc::new(FailingSink));
        ledger.record_tolerant(ResourceRef::server("srv-1", "zone"), Disposition::Owned);
        assert!(
            ledger
                .record_creation_durable(Vec::new(), Some("root"))
                .is_err(),
            "the failing sink must refuse the root record"
        );
        let mut acc = CleanupAccumulator::new(String::from("proj"));

        let allowed = apply_reported_root(
            &ledger,
            &mut acc,
            ReportedRoot::Owned {
                volume_id: String::from("root"),
                family: StorageFamily::Instance,
            },
        );

        assert!(!allowed, "an unwritable root record must block deletion");
        assert!(ledger.has_unknown_outcome());
        assert!(
            acc.failure.causes.iter().any(|cause| {
                cause.contains("reported root volume root")
                    && cause.contains("could not be recorded")
            }),
            "{:?}",
            acc.failure.causes
        );
        assert!(ledger.durable_volume("root").is_none());
    }
}
