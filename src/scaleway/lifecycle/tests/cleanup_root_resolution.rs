//! Cleanup after an operator explicitly resolves an unproven create-time root.
//!
//! The unproven-root guard is not a permanent trap: an operator may supply a
//! verified root identifier or confirm the root was removed. These loopback
//! cases drive the real cleanup path with those ledger states and prove that
//! the owned resources are removed while a replacement volume in slot zero is
//! still preserved rather than inferred as owned.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_flow::{NO_SERVERS, cleanup_with},
    cleanup_root_flow::{REPLACEMENT_VOLUME, SERVER_WITH_REPLACEMENT, SERVER_WITHOUT_VOLUMES},
    http_stub::Reply,
};
use crate::{
    ownership::{AllocationScope, Disposition, ResourceKind, ResourceLedger, ResourceRef},
    scaleway::ScalewayBackend,
};

/// A ledger carrying one owned server and the unproven-root guard.
fn unproven_server_ledger() -> ResourceLedger {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
    ledger
        .record_unproven_creation_durable(vec![(
            ResourceRef::server("srv-1", "zone"),
            Disposition::Owned,
        )])
        .expect("the in-memory ledger records the unproven server");
    ledger
        .mark_outcome_unknown()
        .expect("the in-memory ledger records the unknown outcome");
    ledger
}

/// Scenario: the operator supplies the verified create-time root identifier.
///
/// Invariant: cleanup resolves that root through both APIs, deletes the server
/// and the owned root, and preserves a different volume that now occupies slot
/// zero without ever deleting it.
#[rstest]
#[tokio::test]
async fn a_resolved_root_is_removed_and_a_replacement_is_preserved(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = unproven_server_ledger();
    ledger
        .resolve_unproven_root("original-root")
        .expect("the operator-verified root is accepted");
    let replies = vec![
        Reply::new(
            200,
            r#"{"volume":{"id":"original-root","volume_type":"l_ssd","zone":"zone"}}"#,
        ),
        Reply::new(404, "gone"),
        Reply::new(200, r#"{"volumes":[]}"#),
        Reply::new(200, SERVER_WITH_REPLACEMENT),
        Reply::new(200, SERVER_WITH_REPLACEMENT),
        Reply::new(200, SERVER_WITH_REPLACEMENT),
        Reply::new(200, "{}"),
        Reply::new(200, SERVER_WITHOUT_VOLUMES),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
        Reply::new(404, "gone"),
        Reply::new(200, r#"{"volumes":[]}"#),
        Reply::new(200, r#"{"volumes":[]}"#),
        Reply::new(200, REPLACEMENT_VOLUME),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("the resolved root and server are removed");

    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-1", "zone"))
            && report
                .removed
                .contains(&ResourceRef::instance_volume("original-root", "zone")),
        "the server and verified root must be removed: {report:?}"
    );
    assert!(
        report
            .preserved
            .contains(&ResourceRef::instance_volume("replacement", "zone")),
        "the replacement must be preserved: {report:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE ") && request.contains("/volumes/")),
        "the replacement volume must never be deleted: {requests:?}"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "replacement")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed)
    );
    Ok(())
}

/// Scenario: the operator confirms the unproven root was removed while the
/// server still reports a replacement in slot zero.
///
/// Invariant: cleanup deletes the server and detaches the replacement first,
/// preserving it as borrowed without guessing it was the create-time root.
#[rstest]
#[tokio::test]
async fn a_removed_root_still_preserves_a_replacement_while_deleting_the_server(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = unproven_server_ledger();
    ledger
        .settle_unproven_root_removed()
        .expect("the operator's removal confirmation is accepted");
    let replies = vec![
        Reply::new(200, SERVER_WITH_REPLACEMENT),
        Reply::new(200, SERVER_WITH_REPLACEMENT),
        Reply::new(200, SERVER_WITH_REPLACEMENT),
        Reply::new(200, "{}"),
        Reply::new(200, SERVER_WITHOUT_VOLUMES),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
        Reply::new(200, REPLACEMENT_VOLUME),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("the server is removed while the replacement survives");

    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-1", "zone")),
        "the server must be removed: {report:?}"
    );
    assert!(
        report
            .preserved
            .contains(&ResourceRef::instance_volume("replacement", "zone")),
        "the replacement must be preserved: {report:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE ") && request.contains("/volumes/")),
        "the replacement volume must never be deleted: {requests:?}"
    );
    Ok(())
}

/// Scenario: the operator removed the unproven root and its server already.
///
/// Invariant: cleanup confirms the server absent and reports it removed with
/// no residual, allowing the recovery journal to settle.
#[rstest]
#[tokio::test]
async fn a_removed_root_and_server_verify_cleanup_without_residual(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = unproven_server_ledger();
    ledger
        .settle_unproven_root_removed()
        .expect("the operator's removal confirmation is accepted");
    let replies = vec![Reply::new(404, "gone"), Reply::new(200, NO_SERVERS)];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("absent resources leave no residual");

    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-1", "zone")),
        "the absent server must be reported removed: {report:?}"
    );
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE ")),
        "an absent allocation needs no DELETE: {requests:?}"
    );
    Ok(())
}
