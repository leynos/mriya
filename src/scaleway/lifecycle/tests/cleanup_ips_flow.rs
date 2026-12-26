//! Release of owned public IPs through a loopback Scaleway API.
//!
//! Cleanup deletes a present owned address only when the provider reports it
//! dynamic and the journal did not record it static; a static report or a
//! static journal entry is retained as residual with no delete request. A 404
//! from the release is tolerated, and absence is confirmed by listing; an
//! address the provider still reports after the release is residue, not
//! success.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_flow::{cleanup_with, ledger_with},
    http_stub::Reply,
};
use crate::{
    ownership::{Disposition, ResourceKind, ResourceRef},
    scaleway::ScalewayBackend,
};

/// A public IP the provider still reports.
const PUBLIC_IP: &str = r#"{"ip":{"id":"ip-1","address":"1.2.3.4","dynamic":true}}"#;

/// The same identifier the provider reports as static.
const STATIC_IP: &str = r#"{"ip":{"id":"ip-1","address":"1.2.3.4","dynamic":false}}"#;

/// An empty page for the public IP listing.
const NO_IPS: &str = r#"{"ips":[]}"#;

#[rstest]
#[tokio::test]
async fn an_owned_ip_is_released_and_verified_absent(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::public_ip("ip-1", "zone", true),
        Disposition::Owned,
    )]);
    let replies = vec![
        Reply::new(200, PUBLIC_IP),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_IPS),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("a released address is verified absent");

    assert_eq!(
        report.removed,
        vec![ResourceRef::public_ip("ip-1", "zone", true)]
    );
    assert!(
        requests
            .get(1)
            .is_some_and(|request| request.starts_with("DELETE /instance/v1/zones/zone/ips/ip-1")),
        "{requests:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_ip_already_absent_is_recorded_removed(backend_fixture: ScalewayBackend) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::public_ip("ip-1", "zone", true),
        Disposition::Owned,
    )]);
    let replies = vec![Reply::new(404, "gone"), Reply::new(200, NO_IPS)];

    let (result, _requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("the listing confirms the address is gone");

    assert_eq!(
        report.removed,
        vec![ResourceRef::public_ip("ip-1", "zone", true)]
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_not_found_release_still_verifies_absence(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::public_ip("ip-1", "zone", true),
        Disposition::Owned,
    )]);
    let replies = vec![
        Reply::new(200, PUBLIC_IP),
        Reply::new(404, "gone"),
        Reply::new(404, "gone"),
        Reply::new(200, NO_IPS),
    ];

    let (result, _requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("a 404 from the release is not a failure");

    assert_eq!(
        report.removed,
        vec![ResourceRef::public_ip("ip-1", "zone", true)]
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_ip_still_present_after_release_is_reported(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::public_ip("ip-1", "zone", true),
        Disposition::Owned,
    )]);
    let replies = vec![
        Reply::new(200, PUBLIC_IP),
        Reply::new(204, ""),
        Reply::new(200, PUBLIC_IP),
    ];

    let (result, _requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a still-present address is residual");

    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.cause.contains("still present after release")),
        "{failure:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_provider_static_report_retains_an_owned_address(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::public_ip("ip-1", "zone", true),
        Disposition::Owned,
    )]);
    let replies = vec![Reply::new(200, STATIC_IP)];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a static report does not prove ownership");

    assert!(
        failure.residual.iter().any(|residual| {
            residual.resource.id() == "ip-1"
                && residual
                    .cause
                    .contains("reports the public address as static")
        }),
        "{failure:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE ")),
        "a static address must not be deleted: {requests:?}"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-1")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "cleanup must not change the recorded ownership"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_journal_static_entry_retains_a_dynamic_report(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::public_ip("ip-1", "zone", false),
        Disposition::Owned,
    )]);
    let replies = vec![Reply::new(200, PUBLIC_IP)];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a journal static entry does not prove ownership");

    assert!(
        failure.residual.iter().any(|residual| {
            residual.resource.id() == "ip-1"
                && residual
                    .cause
                    .contains("journal records the public address as static")
        }),
        "{failure:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE ")),
        "an address recorded static must not be deleted: {requests:?}"
    );
    Ok(())
}
