//! Additional cleanup scenarios kept beside the main suite.
//!
//! These cases share the stateful fake harness but are separated so each
//! module stays within the size budget.

use super::{
    base_request,
    cleanup::{Harness, create_running},
};
use crate::{
    backend::Backend,
    ownership::{Disposition, ResourceKind, ResourceLedger},
};

/// Scenario: a crash left the server recorded but its root volume missing.
///
/// Invariant: cleanup recovers the boot volume from the server's own volume
/// map, treats index `"0"` as owned, and deletes it.
#[tokio::test]
async fn an_unrecorded_root_volume_is_cleaned_up() {
    let harness = Harness::new().await.expect("the fake provider must start");
    let request = base_request();
    let created = create_running(&harness, &request).await;
    let server = created
        .entries_of(ResourceKind::Server)
        .into_iter()
        .next()
        .expect("the server must be recorded");
    let ledger = super::ledger();
    ledger
        .record(server.resource, Disposition::Owned)
        .expect("the in-memory ledger persists");

    harness.backend.cleanup(&ledger).await.expect("cleanup");

    assert_eq!(harness.api.server_ids().len(), 0);
    assert_eq!(harness.api.volume_ids(), Vec::<String>::new());
}

/// Scenario: the create response omits a root the provider allocated.
///
/// Invariant: the create fails before recording the root, and cleanup
/// rediscovers it from the server and deletes it.
#[tokio::test]
async fn a_root_omitted_from_the_create_response_is_cleaned_up() {
    let harness = Harness::new().await.expect("the fake provider must start");
    harness.api.configure(|knobs| {
        knobs.omit_root_from_response = true;
        knobs.fail_power_on = true;
    });
    let request = base_request();
    let ledger: ResourceLedger = super::ledger();

    harness
        .backend
        .create(&request, &ledger)
        .await
        .expect_err("the power-on is rejected after the omitted root");
    assert_eq!(ledger.entries_of(ResourceKind::InstanceVolume), Vec::new());

    harness.backend.cleanup(&ledger).await.expect("cleanup");

    assert_eq!(harness.api.server_ids().len(), 0);
    assert_eq!(harness.api.volume_ids(), Vec::<String>::new());
}

/// Scenario: the server's root is an SBS Block volume.
///
/// Invariant: cleanup deletes the SBS root without spending the volume
/// reconciliation budget on an unrelated Instances API lookup.
#[tokio::test]
async fn an_sbs_root_volume_is_cleaned_up() {
    let harness = Harness::new().await.expect("the fake provider must start");
    harness.api.configure(|knobs| knobs.sbs_root_volume = true);
    let request = base_request();
    let ledger = create_running(&harness, &request).await;
    assert_eq!(harness.api.block_volume_ids().len(), 1);

    harness.backend.cleanup(&ledger).await.expect("cleanup");

    assert_eq!(harness.api.server_ids().len(), 0);
    assert_eq!(harness.api.block_volume_ids(), Vec::<String>::new());
}

/// Scenario: a create is still unresolved and the tag matches nothing.
///
/// Invariant: cleanup reports the unknown allocation instead of settling it,
/// so the journal survives for a later recovery attempt.
#[tokio::test]
async fn an_unresolved_create_keeps_the_journal() {
    let harness = Harness::new().await.expect("the fake provider must start");
    let ledger = super::ledger();
    ledger
        .mark_outcome_unknown()
        .expect("the in-memory ledger persists");

    let failure = harness
        .backend
        .cleanup(&ledger)
        .await
        .expect_err("an unmatched unknown create must not settle");

    assert!(
        failure.to_string().contains("allocation outcome unknown"),
        "{failure}"
    );
    assert!(ledger.has_unknown_outcome());
}
