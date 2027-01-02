//! Replay of a legacy guard-only journal carrying an owned duplicate address.
//!
//! A journal written before per-address unaccounted entries were recorded
//! carries only the boolean public-address guard. On that build a duplicate
//! address whose legacy single field omitted `dynamic` could be recorded as
//! owned while the guard was set, so replay cannot tell which owned address
//! the guard stands for. Cleanup must retain every owned address, send no IP
//! request, and keep the journal until an operator resolves the guard.

use std::{collections::BTreeMap, sync::Arc};

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    create_root_cancel::SnapshotSink,
    fake_api::{FakeApi, FakeIp, FakeServer},
};
use crate::{
    backend::Backend,
    ownership::{ClearOutcome, Disposition, LedgerSink, ResourceKind, UnaccountedPublicAddress},
    recovery::JournalRecord,
    scaleway::ScalewayBackend,
};

/// A version-1 guard-only journal as the earlier build wrote it: the boolean
/// guard is set, no per-address entries exist, and the duplicate `ip-dup` was
/// recorded as owned.
const LEGACY_GUARD_ONLY_JOURNAL: &str = r#"{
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
    "outcome_unknown": true,
    "pending_create": "server",
    "reported_root_id": "vol-sbs-root-recorded",
    "public_addresses_unaccounted": true
}"#;

/// Seeds the fake provider with the recorded server and its present address.
///
/// The address is present and the fake accepts a delete, so a missing DELETE
/// proves cleanup chose not to release it.
fn seed_present_resources(api: &FakeApi) {
    let ip = FakeIp {
        id: String::from("ip-dup"),
        address: String::from("192.0.2.10"),
        dynamic: true,
        tags: Vec::new(),
        project: String::new(),
        zone: String::new(),
    };
    let mut state = api.lock();
    state.ips.insert(ip.id.clone(), ip.clone());
    state.servers.insert(
        String::from("srv-sbs-recorded"),
        FakeServer {
            id: String::from("srv-sbs-recorded"),
            zone: String::from("fr-par-2"),
            project: String::from("proj"),
            state: String::from("stopped"),
            tags: vec![String::from("mriya-alloc-legacy")],
            volumes: BTreeMap::new(),
            ips: vec![ip],
        },
    );
}

/// Scenario: a legacy guard-only journal with an owned duplicate address is
/// replayed through cleanup while the provider still reports the address.
///
/// Invariant: restoring the guard-only journal yields an unknown-count entry,
/// cleanup retains every owned address without probing or releasing it, and
/// both the server and the journal remain until the operator resolves the
/// guard.
#[rstest]
#[tokio::test]
async fn a_guard_only_journal_retains_an_owned_address(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let record: JournalRecord = serde_json::from_str(LEGACY_GUARD_ONLY_JOURNAL)
        .context("the legacy guard-only journal should decode")?;
    assert!(
        record.public_addresses_unaccounted,
        "the legacy journal carries only the boolean guard"
    );
    assert!(
        record.unaccounted_public_addresses.is_empty(),
        "the legacy journal predates per-address entries"
    );
    let sink = Arc::new(SnapshotSink::default());
    let ledger = record.restore_ledger(Arc::clone(&sink) as Arc<dyn LedgerSink>)?;
    assert_eq!(
        ledger.unaccounted_public_addresses(),
        vec![UnaccountedPublicAddress::unknown_count()],
        "a guard-only journal must restore as an unknown count"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-dup")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "the legacy journal recorded the duplicate address as owned"
    );

    let api = FakeApi::start().await?;
    seed_present_resources(&api);
    let mut backend = backend_fixture;
    backend.instance_api_base = String::from(api.instance_base());
    backend.block_api_base = String::from(api.block_base());

    let failure = backend
        .cleanup(&ledger)
        .await
        .expect_err("the unknown-count guard blocks release of the owned address");

    assert!(
        failure.residual.iter().any(|residual| {
            residual.resource.id() == "srv-sbs-recorded"
                && residual
                    .cause
                    .contains("reported public address is unaccounted for")
        }),
        "{failure:?}"
    );
    assert!(
        failure.residual.iter().any(|residual| {
            residual.resource.id() == "ip-dup"
                && residual
                    .cause
                    .contains("unidentified or its count is unknown")
        }),
        "the retained address must be named as residual: {failure:?}"
    );
    assert_eq!(
        api.server_ids(),
        vec![String::from("srv-sbs-recorded")],
        "the guarded server must be retained"
    );
    assert_eq!(
        api.ip_ids(),
        vec![String::from("ip-dup")],
        "the provider still reports the owned address as present"
    );
    let requests = api.lock().requests.clone();
    assert!(
        !requests.iter().any(|request| request.contains("/ips/")),
        "no owned address may be probed or released while the guard is unknown-count: {requests:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE ")),
        "no resource may be deleted while the guard is unresolved: {requests:?}"
    );
    assert!(
        ledger.has_unaccounted_public_addresses(),
        "the guard must stay set after cleanup"
    );
    assert!(
        ledger.has_unknown_outcome(),
        "the outcome must stay unknown after cleanup"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::PublicIp, "ip-dup")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "cleanup must not change the recorded ownership"
    );
    assert_eq!(
        ledger.clear_journal()?,
        ClearOutcome::KeptUnknownOutcome,
        "the journal must be retained while the guard is unresolved"
    );
    let snapshot = sink.latest().context("the replay persisted a snapshot")?;
    assert!(
        snapshot.public_addresses_unaccounted,
        "the persisted guard must stay set"
    );
    assert_eq!(
        snapshot.unaccounted_public_addresses,
        vec![UnaccountedPublicAddress::unknown_count()],
        "the restored guard must persist as an unknown count"
    );
    assert!(
        snapshot.outcome_unknown,
        "the persisted outcome must stay unknown"
    );
    Ok(())
}
