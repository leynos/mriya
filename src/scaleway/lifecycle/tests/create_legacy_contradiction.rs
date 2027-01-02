//! Replay of a legacy unguarded journal with a contradictory address report.
//!
//! An earlier build kept the first of two create response fields that named
//! the same address with different allocation types, and set no unaccounted
//! guard because both entries carried a type. That journal could record the
//! address as owned even when the provider reports it static. Both writers
//! use journal version 1, so replay relies on the provider's current report:
//! cleanup must retain an owned address the provider reports static instead
//! of releasing it without ownership evidence, and still release one the
//! provider reports dynamic.

use std::{collections::BTreeMap, sync::Arc};

use anyhow::{Context, Result, ensure};
use rstest::rstest;

use super::{
    backend_fixture,
    create_root_cancel::SnapshotSink,
    fake_api::{FakeApi, FakeIp, FakeServer},
};
use crate::{
    backend::Backend,
    ownership::{Disposition, LedgerSink, ResourceKind},
    recovery::JournalRecord,
    scaleway::ScalewayBackend,
};

/// A version-1 unguarded journal as an earlier build wrote it after
/// contradictory address metadata: the address is owned with a dynamic type
/// and no guard, and the reported root has already been removed.
const LEGACY_UNGUARDED_JOURNAL: &str = r#"{
    "version": 1,
    "allocation": "mriya-alloc-legacy",
    "scope": { "zone": "fr-par-2", "project_id": "proj" },
    "entries": [
        {
            "resource": { "kind": "server", "id": "srv-sbs-recorded", "zone": "fr-par-2" },
            "disposition": "owned"
        },
        {
            "resource": {
                "kind": "public-ip",
                "id": "ip-dup",
                "zone": "fr-par-2",
                "ip_dynamic": true
            },
            "disposition": "owned"
        }
    ],
    "outcome_unknown": false,
    "reported_root_id": "vol-sbs-root-recorded"
}"#;

/// Restores the legacy journal into a ledger backed by `sink`.
fn restore_legacy_journal(sink: &Arc<SnapshotSink>) -> Result<crate::ownership::ResourceLedger> {
    let record: JournalRecord = serde_json::from_str(LEGACY_UNGUARDED_JOURNAL)
        .context("the legacy unguarded journal should decode")?;
    ensure!(
        !record.public_addresses_unaccounted,
        "the legacy journal carries no address guard"
    );
    ensure!(
        record.unaccounted_public_addresses.is_empty(),
        "the legacy journal predates per-address entries"
    );
    ensure!(
        !record.root_unproven,
        "the legacy journal recorded its reported root"
    );
    let ledger = record.restore_ledger(Arc::clone(sink) as Arc<dyn LedgerSink>)?;
    Ok(ledger)
}

/// Seeds the fake provider with the recorded server and a present address
/// carrying `dynamic` and `attached`.
fn seed_present_resources(api: &FakeApi, dynamic: bool, attached: bool) {
    let ip = FakeIp {
        id: String::from("ip-dup"),
        address: String::from("192.0.2.10"),
        dynamic,
        tags: Vec::new(),
        project: String::new(),
        zone: String::new(),
    };
    let mut state = api.lock();
    state.ips.insert(ip.id.clone(), ip.clone());
    let ips = if attached { vec![ip] } else { Vec::new() };
    state.servers.insert(
        String::from("srv-sbs-recorded"),
        FakeServer {
            id: String::from("srv-sbs-recorded"),
            zone: String::from("fr-par-2"),
            project: String::from("proj"),
            state: String::from("stopped"),
            tags: vec![String::from("mriya-alloc-legacy")],
            volumes: BTreeMap::new(),
            ips,
        },
    );
}

/// Scenario: a legacy unguarded journal owns `ip-dup`, then the provider
/// reports that same identifier static and present.
///
/// Invariant: cleanup sends no IP release request, retains `ip-dup` as
/// residual naming the static report, and leaves ownership and the journal's
/// guard state unchanged.
#[rstest]
#[tokio::test]
async fn a_legacy_owned_address_reported_static_is_not_released(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(SnapshotSink::default());
    let ledger = restore_legacy_journal(&sink)?;
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-dup")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "the legacy journal recorded the address as owned"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-dup")
            .and_then(|entry| entry.resource.ip_dynamic()),
        Some(true),
        "the legacy journal recorded a dynamic allocation type"
    );
    assert!(!ledger.has_unaccounted_public_addresses());

    let api = FakeApi::start().await?;
    seed_present_resources(&api, false, true);
    let mut backend = backend_fixture;
    backend.instance_api_base = String::from(api.instance_base());
    backend.block_api_base = String::from(api.block_base());

    let failure = backend
        .cleanup(&ledger)
        .await
        .expect_err("a static address report does not prove ownership");

    assert!(
        failure.residual.iter().any(|residual| {
            residual.resource.id() == "ip-dup"
                && residual
                    .cause
                    .contains("reports the public address as static")
        }),
        "the retained address must name the static report: {failure:?}"
    );
    let requests = api.lock().requests.clone();
    assert!(
        !requests
            .iter()
            .any(|request| { request.starts_with("DELETE ") && request.contains("/ips/") }),
        "a static address must not be released: {requests:?}"
    );
    assert_eq!(
        api.ip_ids(),
        vec![String::from("ip-dup")],
        "the provider still reports the address as present"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-dup")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "cleanup must not change the recorded ownership"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-dup")
            .and_then(|entry| entry.resource.ip_dynamic()),
        Some(true),
        "cleanup must not rewrite the recorded allocation type"
    );
    assert!(
        !ledger.has_unaccounted_public_addresses(),
        "cleanup must not invent a guard the legacy journal never had"
    );
    assert!(
        !ledger.has_unknown_outcome(),
        "the legacy journal's outcome flag must stay clear"
    );
    Ok(())
}

/// Scenario: the same legacy unguarded journal owns `ip-dup`, and the
/// provider reports that identifier dynamic and present after the server is
/// gone.
///
/// Invariant: cleanup releases the address through its API and verifies its
/// absence, so the evidence rule does not retain a proven dynamic address.
#[rstest]
#[tokio::test]
async fn a_legacy_owned_address_reported_dynamic_is_released(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(SnapshotSink::default());
    let ledger = restore_legacy_journal(&sink)?;

    let api = FakeApi::start().await?;
    seed_present_resources(&api, true, false);
    let mut backend = backend_fixture;
    backend.instance_api_base = String::from(api.instance_base());
    backend.block_api_base = String::from(api.block_base());

    let report = backend
        .cleanup(&ledger)
        .await
        .expect("a dynamic report proves the owned address");

    assert!(
        report
            .removed
            .iter()
            .any(|resource| resource.id() == "ip-dup"),
        "the report must record the released address: {report:?}"
    );
    let requests = api.lock().requests.clone();
    assert!(
        requests
            .iter()
            .any(|request| request.starts_with("DELETE /instance/v1/zones/fr-par-2/ips/ip-dup")),
        "cleanup must release the address through its API: {requests:?}"
    );
    assert!(api.ip_ids().is_empty(), "the address must be gone");
    Ok(())
}
