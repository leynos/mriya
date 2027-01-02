//! Reported-root presence checks during cleanup.
//!
//! These cases pin the dual presence lookup that resolves a create-reported
//! root without guessing from one API's 404. A Block Storage GET 404 whose
//! listing still contains the root must resolve as Block Storage; a failed
//! presence read must keep the allocation unresolved and block server
//! deletion; two confirmed absences need no family guess; and a replayed
//! journal snapshot follows the same rules.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_flow::{NO_SERVERS, NO_VOLUMES, cleanup_with},
    fake_api::{FakeApi, FakeVolume},
    http_stub::Reply,
};
use crate::{
    backend::Backend,
    ownership::{
        AllocationScope,
        AllocationTag,
        Disposition,
        LedgerEntry,
        LedgerSnapshot,
        ResourceKind,
        ResourceLedger,
        ResourceRef,
    },
    scaleway::ScalewayBackend,
};

/// A ledger owning `srv-1` with `root` recorded as the create-reported root.
fn server_ledger_with_reported_root(root: &str) -> ResourceLedger {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
    ledger
        .record_creation_durable(
            vec![(ResourceRef::server("srv-1", "zone"), Disposition::Owned)],
            Some(root),
        )
        .expect("the in-memory ledger persists");
    ledger
}

/// The Instances row for a present local root.
fn instance_root_present(root: &str) -> Reply {
    Reply::new(
        200,
        format!(r#"{{"volume":{{"id":"{root}","volume_type":"l_ssd","zone":"zone"}}}}"#),
    )
}

/// A stopped server for the presence read a blocked teardown performs.
fn stopped_server() -> Reply {
    Reply::new(
        200,
        concat!(
            r#"{"server":{"id":"srv-1","zone":"zone","project":"proj","state":"stopped","#,
            r#""tags":[],"allowed_actions":[],"volumes":{}}}"#,
        ),
    )
}

/// Scenario: the Block Storage GET answers 404 while its listing still finds
/// the root.
///
/// Invariant: the family resolves to Block Storage, the volume is deleted
/// through that API, and no Instances entry is invented.
#[rstest]
#[tokio::test]
async fn a_block_get_404_with_a_listed_root_still_resolves_block_storage(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    let api = FakeApi::start().await?;
    backend_fixture.instance_api_base = String::from(api.instance_base());
    backend_fixture.block_api_base = String::from(api.block_base());
    api.lock().block_volumes.insert(
        String::from("original-root"),
        FakeVolume {
            id: String::from("original-root"),
            zone: String::from("zone"),
            volume_type: String::from("sbs_volume"),
            size: 20_000_000_000,
            attached_to: None,
            tags: Vec::new(),
            project: String::new(),
        },
    );
    api.configure(|knobs| knobs.hide_block_get = true);
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
    ledger.record_creation_durable(Vec::new(), Some("original-root"))?;

    let report = backend_fixture.cleanup(&ledger).await?;

    assert!(
        report
            .removed
            .contains(&ResourceRef::block_volume("original-root", "zone")),
        "the root must be verified absent through Block Storage: {report:?}"
    );
    assert!(
        report
            .removed
            .iter()
            .all(|resource| resource.kind() != ResourceKind::InstanceVolume),
        "a Block GET 404 must not invent an Instances volume: {report:?}"
    );
    assert!(
        api.block_volume_ids().is_empty(),
        "the block root must be deleted"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::BlockVolume, "original-root")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "original-root")
            .is_none(),
        "no Instances family entry may be recorded"
    );
    Ok(())
}

/// Scenario: the Instances presence read is denied while resolving the root.
///
/// Invariant: cleanup reports the unresolved root, keeps the allocation
/// unknown, and does not delete the server.
#[rstest]
#[tokio::test]
async fn an_instance_presence_failure_keeps_the_root_unresolved_and_blocks_delete(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = server_ledger_with_reported_root("original-root");
    let replies = vec![Reply::new(403, "denied"), stopped_server()];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a denied presence read leaves the root unresolved");

    assert!(
        failure.causes.iter().any(|cause| {
            cause.contains("reported root volume original-root")
                && cause.contains("could not be resolved")
        }),
        "{failure:?}"
    );
    assert!(
        ledger.has_unknown_outcome(),
        "the journal must stay unknown"
    );
    assert_eq!(
        requests.len(),
        2,
        "the denied Instances read and the blocked-server presence check run"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE ")),
        "the server must not be deleted: {requests:?}"
    );
    assert!(ledger.find(ResourceKind::Server, "srv-1").is_some());
    Ok(())
}

/// Scenario: the Block Storage presence read fails after the Instances read.
///
/// Invariant: either presence failure leaves the root unresolved, so a failed
/// second check cannot settle the allocation or allow deletion.
#[rstest]
#[tokio::test]
async fn a_block_presence_failure_keeps_the_root_unresolved_and_blocks_delete(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = server_ledger_with_reported_root("original-root");
    let replies = vec![
        instance_root_present("original-root"),
        Reply::new(403, "denied"),
        stopped_server(),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("the failed Block presence read leaves the root unresolved");

    assert!(
        failure.causes.iter().any(|cause| {
            cause.contains("reported root volume original-root")
                && cause.contains("could not be resolved")
        }),
        "{failure:?}"
    );
    assert!(
        ledger.has_unknown_outcome(),
        "the journal must stay unknown"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE ")),
        "the server must not be deleted: {requests:?}"
    );
    Ok(())
}

/// Scenario: both presence reads confirm the reported root absent.
///
/// Invariant: cleanup settles without guessing a family, still removes the
/// absent server, and records no volume under either API.
#[rstest]
#[tokio::test]
async fn confirmed_absence_needs_no_family_guess(backend_fixture: ScalewayBackend) -> Result<()> {
    let ledger = server_ledger_with_reported_root("original-root");
    let replies = vec![
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
    ];

    let (result, _requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("two confirmed absences settle the root");

    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-1", "zone")),
        "{report:?}"
    );
    assert!(
        !ledger.has_unknown_outcome(),
        "a confirmed absence is settled"
    );
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "original-root")
            .is_none()
            && ledger
                .find(ResourceKind::BlockVolume, "original-root")
                .is_none(),
        "confirmed absence must not invent a family entry"
    );
    Ok(())
}

/// Scenario: a journal snapshot restored for replay records the unresolved
/// reported root and an unknown outcome.
///
/// Invariant: replay resolves the root through both presence reads before
/// deleting the server, and settles on confirmed absence without a family
/// guess.
#[rstest]
#[tokio::test]
async fn a_replayed_journal_resolves_the_reported_root_before_settling(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    backend_fixture.wait_timeout = std::time::Duration::ZERO;
    let scope = AllocationScope::new("zone", "proj");
    let snapshot = LedgerSnapshot {
        allocation: AllocationTag::generate(),
        scope: scope.clone(),
        entries: vec![LedgerEntry::new(
            ResourceRef::server("srv-1", "zone"),
            Disposition::Owned,
        )],
        outcome_unknown: true,
        pending_create: None,
        format_pending: false,
        format_pending_volume: None,
        reported_root_id: Some(String::from("original-root")),
        attachment_uncertain: None,
        root_unproven: false,
        public_addresses_unaccounted: false,
        unaccounted_public_addresses: Vec::new(),
    };
    let ledger = ResourceLedger::in_memory(scope);
    ledger.restore_snapshot(snapshot)?;
    let replies = vec![
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
    ];

    let (result, _requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("replay resolves the reported root and removes the server");

    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-1", "zone")),
        "{report:?}"
    );
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "original-root")
            .is_none()
            && ledger
                .find(ResourceKind::BlockVolume, "original-root")
                .is_none(),
        "replay must not guess a family for a root confirmed absent"
    );
    Ok(())
}
