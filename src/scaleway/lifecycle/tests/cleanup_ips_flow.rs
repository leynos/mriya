//! Release of owned public IPs through a loopback Scaleway API.
//!
//! A dynamic address is released with its server, so absence is the expected
//! outcome and needs no delete. A static address is released explicitly and
//! then verified absent; an address the provider still reports after the
//! release is residue, not success.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_flow::{cleanup_with, ledger_with},
    http_stub::Reply,
};
use crate::{
    ownership::{Disposition, ResourceRef},
    scaleway::ScalewayBackend,
};

/// A public IP the provider still reports.
const PUBLIC_IP: &str = r#"{"ip":{"id":"ip-1","address":"1.2.3.4","dynamic":true}}"#;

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
