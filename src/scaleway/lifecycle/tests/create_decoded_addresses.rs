//! Decoded create responses whose public-address entries are not usable.
//!
//! A body with a missing, null, or blank address identifier decodes through the
//! ordinary model, and an address whose allocation type is absent has no
//! verifiable ownership. These cases drive the production create path and
//! require each such response to persist a durable address guard, fail the
//! create as unresolved, and send no rollback delete.

use std::sync::Arc;

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    create_flow::{
        catalogue_reply,
        empty_image_page,
        image_page,
        request_ledger,
        run_create_with_ledger,
    },
    http_stub::Reply,
};
use crate::{
    bench::lifecycle::RecordingSink,
    ownership::{Disposition, ResourceKind, ResourceLedger, UnaccountedPublicAddress},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// Builds a recorded create reply whose legacy address is replaced by
/// `public_ips`.
fn create_reply_with_public_ips(entries: serde_json::Value) -> Result<Reply> {
    let mut body: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/create-server-sbs-recorded.json"))
            .context("the recorded create fixture should be JSON")?;
    let server = body
        .pointer_mut("/server")
        .and_then(serde_json::Value::as_object_mut)
        .context("the recorded fixture should carry a server object")?;
    server.insert(String::from("public_ip"), serde_json::Value::Null);
    server.insert(String::from("public_ips"), entries);
    Ok(Reply::new(
        201,
        serde_json::to_string(&body).context("the recovered body should encode")?,
    ))
}

/// Scenario: a decoded response reports a public address without a usable
/// identifier.
///
/// Invariant: the create fails as unresolved, the address guard is durable,
/// and no DELETE is sent, so a later rollback cannot lose the address.
#[rstest]
#[case::missing_id(serde_json::json!([{"address": "192.0.2.10", "dynamic": true}]))]
#[case::null_id(serde_json::json!([{"id": null, "address": "192.0.2.10", "dynamic": true}]))]
#[case::blank_id(serde_json::json!([{"id": "   ", "address": "192.0.2.10", "dynamic": true}]))]
#[tokio::test]
async fn a_decoded_address_without_a_usable_identifier_stays_unresolved(
    backend_fixture: ScalewayBackend,
    #[case] entries: serde_json::Value,
) -> Result<()> {
    let ledger = request_ledger();
    let response = create_reply_with_public_ips(entries)?;
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        response,
    ];
    let (result, requests, _events) = run_create_with_ledger(
        backend_fixture,
        ledger.clone(),
        replies,
        Arc::new(RecordingSink::default()),
    )
    .await?;

    let error = result.expect_err("an unusable address identifier must fail the create");
    let ScalewayBackendError::AllocationOutcomeUnknown { detail, .. } = &error else {
        panic!("expected an unknown allocation outcome, got {error:?}");
    };
    assert!(
        detail.contains("public address") && detail.contains("srv-sbs-recorded"),
        "{detail}"
    );
    assert_unresolved_address_guard(&ledger, &requests);
    assert_eq!(
        ledger.entries_of(ResourceKind::PublicIp).len(),
        0,
        "an entry without an identifier cannot be recorded as an allocation"
    );
    Ok(())
}

/// Scenario: a decoded response reports an address whose allocation type is
/// absent.
///
/// Invariant: the address is not classified as owned, the guard stays set, and
/// no DELETE is sent while the type cannot be verified.
#[rstest]
#[tokio::test]
async fn a_decoded_address_without_a_known_type_is_not_owned_and_stays_unresolved(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = request_ledger();
    let response = create_reply_with_public_ips(serde_json::json!([
        {"id": "ip-untyped", "address": "192.0.2.10"}
    ]))?;
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        response,
    ];
    let (result, requests, _events) = run_create_with_ledger(
        backend_fixture,
        ledger.clone(),
        replies,
        Arc::new(RecordingSink::default()),
    )
    .await?;

    let error = result.expect_err("an untyped address must fail the create");
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );
    assert_unresolved_address_guard(&ledger, &requests);
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-untyped")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed),
        "an address without a verified type must not be recorded as owned"
    );
    assert_eq!(
        ledger.unaccounted_public_addresses(),
        vec![UnaccountedPublicAddress::identified("ip-untyped")]
    );
    Ok(())
}

/// Scenario: a decoded response reports two addresses without a known type.
///
/// Invariant: the guard lists both identifiers, both stay borrowed, and no
/// DELETE is sent until each is resolved.
#[rstest]
#[tokio::test]
async fn two_decoded_addresses_without_a_known_type_are_both_recorded(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = request_ledger();
    let response = create_reply_with_public_ips(serde_json::json!([
        {"id": "ip-first", "address": "192.0.2.10"},
        {"id": "ip-second", "address": "192.0.2.11"}
    ]))?;
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        response,
    ];
    let (result, requests, _events) = run_create_with_ledger(
        backend_fixture,
        ledger.clone(),
        replies,
        Arc::new(RecordingSink::default()),
    )
    .await?;

    let error = result.expect_err("untyped addresses must fail the create");
    assert!(
        matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
        "{error:?}"
    );
    assert_unresolved_address_guard(&ledger, &requests);
    assert_eq!(
        ledger.unaccounted_public_addresses(),
        vec![
            UnaccountedPublicAddress::identified("ip-first"),
            UnaccountedPublicAddress::identified("ip-second"),
        ]
    );
    for id in ["ip-first", "ip-second"] {
        assert_eq!(
            ledger
                .find(ResourceKind::PublicIp, id)
                .map(|entry| entry.disposition),
            Some(Disposition::Borrowed),
            "the untyped address {id} must stay borrowed"
        );
    }
    Ok(())
}

/// Asserts the guard, server record, unknown outcome, and absence of DELETE.
fn assert_unresolved_address_guard(ledger: &ResourceLedger, requests: &[String]) {
    assert!(
        ledger
            .find(ResourceKind::Server, "srv-sbs-recorded")
            .is_some(),
        "the server must be recorded before any teardown"
    );
    assert!(
        ledger.has_unaccounted_public_addresses(),
        "the address-uncertainty guard must be durable"
    );
    assert!(
        ledger.has_unknown_outcome(),
        "the allocation outcome must stay unknown"
    );
    assert_eq!(
        requests.len(),
        4,
        "only the catalogue, image, and create requests may run: {requests:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|captured| captured.starts_with("DELETE ")),
        "no rollback delete may run while an address is unaccounted for: {requests:?}"
    );
}
