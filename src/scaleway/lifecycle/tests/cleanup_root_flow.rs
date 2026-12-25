//! Cleanup flow for create-reported root evidence across lost and replaced
//! roots.
//!
//! Cleanup must resolve a create-reported root even when no volume entry exists
//! and the server no longer exposes it, and it must never claim a replacement
//! occupying slot `"0"`. These loopback cases pin the verification pass and
//! its refusal or recovery when the family lookup fails.

use std::time::Duration;

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_flow::{NO_SERVERS, NO_VOLUMES, cleanup_with},
    create_flow_recovery::server_read,
    http_stub::Reply,
};
use crate::{
    ownership::{AllocationScope, Disposition, ResourceKind, ResourceLedger, ResourceRef},
    scaleway::ScalewayBackend,
};

/// A server response whose slot-zero volume is a replacement.
pub(super) const SERVER_WITH_REPLACEMENT: &str = concat!(
    r#"{"server":{"id":"srv-1","zone":"zone","project":"proj","state":"stopped","#,
    r#""tags":[],"allowed_actions":[],"volumes":{"#,
    r#""0":{"id":"replacement","volume_type":"l_ssd","zone":"zone"}}}}"#,
);

/// The same server after the replacement was detached.
pub(super) const SERVER_WITHOUT_VOLUMES: &str = concat!(
    r#"{"server":{"id":"srv-1","zone":"zone","project":"proj","state":"stopped","#,
    r#""tags":[],"allowed_actions":[],"volumes":{}}}"#,
);

/// The preserved replacement volume, reported detached.
pub(super) const REPLACEMENT_VOLUME: &str =
    r#"{"volume":{"id":"replacement","volume_type":"l_ssd","zone":"zone"}}"#;

/// A ledger owning the server and recording `root` as create-time evidence.
fn server_ledger_with_root_evidence(root: &str) -> ResourceLedger {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
    ledger
        .record_creation_durable(
            vec![(ResourceRef::server("srv-1", "zone"), Disposition::Owned)],
            Some(root),
        )
        .expect("the in-memory ledger persists");
    ledger
}

/// A server object tagged with `tag` and carrying the replacement root.
fn tagged_server(tag: &str) -> String {
    serde_json::json!({
        "id": "srv-1",
        "zone": "zone",
        "project": "proj",
        "state": "stopped",
        "tags": [tag],
        "allowed_actions": [],
        "volumes": {
            "0": {"id": "replacement", "volume_type": "l_ssd", "zone": "zone"}
        }
    })
    .to_string()
}

/// Scenario: the server reports a replacement whose family is `l_ssd`, while
/// create evidence names the lost original root.
///
/// Invariant: the replacement is detached and preserved, and the original root
/// is resolved through its family and verified absent, so settlement cannot
/// discard an unverified allocation.
#[rstest]
#[tokio::test]
async fn a_replacement_root_is_preserved_and_the_reported_root_is_verified_gone(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = server_ledger_with_root_evidence("original-root");
    let replies = vec![
        // Before deleting the server, the reported root resolves through both
        // APIs as an Instances volume.
        Reply::new(
            200,
            r#"{"volume":{"id":"original-root","volume_type":"l_ssd","zone":"zone"}}"#,
        ),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, SERVER_WITH_REPLACEMENT),
        Reply::new(200, SERVER_WITH_REPLACEMENT),
        Reply::new(200, SERVER_WITH_REPLACEMENT),
        Reply::new(200, "{}"),
        Reply::new(200, SERVER_WITHOUT_VOLUMES),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, REPLACEMENT_VOLUME),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("the replacement is preserved and the original root removed");

    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-1", "zone"))
            && report
                .removed
                .contains(&ResourceRef::instance_volume("original-root", "zone")),
        "both the server and the reported root must be verified gone: {report:?}"
    );
    assert!(
        report
            .preserved
            .contains(&ResourceRef::instance_volume("replacement", "zone")),
        "the replacement root must be preserved: {report:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE ") && request.contains("/volumes/")),
        "a replacement volume must never be deleted: {requests:?}"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "replacement")
            .map(|entry| entry.disposition),
        Some(Disposition::Borrowed)
    );
    Ok(())
}

/// Scenario: the first cleanup cannot decide the reported root's family.
///
/// Invariant: the allocation stays unknown and cleanup fails; a later cleanup
/// resolves the family, verifies the root absent, and succeeds without the
/// server ever reporting that root.
#[rstest]
#[tokio::test]
async fn a_failed_root_family_lookup_stays_unknown_until_a_later_cleanup_verifies_it(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = server_ledger_with_root_evidence("original-root");
    let first_replies = vec![
        Reply::new(
            200,
            r#"{"volume":{"id":"original-root","volume_type":"l_ssd","zone":"zone"}}"#,
        ),
        Reply::new(403, "denied"),
        // The blocked server is still checked for a safe power-off.
        Reply::new(200, SERVER_WITH_REPLACEMENT),
    ];

    let (first, first_requests) = cleanup_with(backend_fixture, &ledger, first_replies).await?;
    let failure = first.expect_err("an undecidable root keeps cleanup failing");
    assert!(
        failure.causes.iter().any(|cause| {
            cause.contains("reported root volume original-root")
                && cause.contains("could not be resolved")
        }),
        "{failure:?}"
    );
    assert!(
        ledger.has_unknown_outcome(),
        "an unverified reported root must keep the journal unknown"
    );
    assert!(
        !first_requests
            .iter()
            .any(|request| request.starts_with("DELETE ")),
        "the server must not be deleted while the reported root is unresolved: {first_requests:?}"
    );

    let mut second_backend = super::backend_fixture();
    second_backend.wait_timeout = Duration::ZERO;
    let second_replies = vec![
        // Both identity-checked presence reads confirm the root absent.
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        // The server itself is also confirmed absent.
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
    ];

    let (second, _second_requests) = cleanup_with(second_backend, &ledger, second_replies).await?;
    let report = second.expect("the later cleanup verifies the reported root absent");

    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-1", "zone")),
        "the absent server must be removed: {report:?}"
    );
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "original-root")
            .is_none()
            && ledger
                .find(ResourceKind::BlockVolume, "original-root")
                .is_none(),
        "a root confirmed absent by both APIs needs no family guess"
    );
    Ok(())
}

/// Scenario: tag reconciliation recovers a server reporting a replacement at
/// slot zero.
///
/// Invariant: the tagged server is recorded, but the later listing does not
/// supply create-time root evidence; the root stays unproven and the server
/// and replacement are kept while recovery still depends on the server's
/// attachment map.
#[rstest]
#[tokio::test]
async fn a_tag_reconciled_replacement_root_stays_unproven(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
    ledger
        .mark_outcome_unknown()
        .expect("the in-memory ledger records the unknown outcome");
    let tag = ledger.tag().as_str().to_owned();
    let server = tagged_server(&tag);
    let replies = vec![
        Reply::new(200, format!(r#"{{"servers":[{server}]}}"#)),
        Reply::new(200, NO_SERVERS),
        server_read("srv-1"),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("a tag-reconciled server has an unproven root");

    assert_eq!(ledger.reported_root_id(), None);
    assert!(
        ledger.has_unproven_root(),
        "the tag-reconciled root must stay marked unproven"
    );
    assert!(
        failure
            .causes
            .iter()
            .any(|cause| cause.contains("create-time root volume could not be proven")),
        "{failure:?}"
    );
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "replacement")
            .is_none()
            && ledger
                .find(ResourceKind::BlockVolume, "replacement")
                .is_none(),
        "a tag-only listing cannot prove slot zero was created by this run"
    );
    assert!(
        failure.residual.iter().any(|residual| {
            residual.resource.id() == "srv-1"
                && residual.resource.zone() == "zone"
                && residual
                    .cause
                    .contains("retained while the create-time root volume is unproven")
        }),
        "the blocked server must be named with its zone: {failure:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE ")),
        "the server and replacement must stay while the root is unproven: {requests:?}"
    );
    Ok(())
}

/// Scenario: a server is retained because its create-time root is unproven.
///
/// Invariant: cleanup powers the retained server off without deleting it, and
/// names the server identifier and zone as residual so an operator can act.
#[rstest]
#[tokio::test]
async fn an_unproven_root_powers_off_a_running_retained_server(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
    ledger
        .record(ResourceRef::server("srv-1", "zone"), Disposition::Owned)
        .expect("the in-memory ledger records the server");
    ledger
        .mark_root_unproven()
        .expect("the in-memory ledger records the marker");
    let running = Reply::new(
        200,
        serde_json::json!({
            "server": {
                "id": "srv-1",
                "zone": "zone",
                "project": "proj",
                "state": "running",
                "allowed_actions": ["poweroff"]
            }
        })
        .to_string(),
    );
    let stopped = Reply::new(
        200,
        serde_json::json!({
            "server": {
                "id": "srv-1",
                "zone": "zone",
                "project": "proj",
                "state": "stopped"
            }
        })
        .to_string(),
    );
    let replies = vec![running, Reply::new(200, "{}"), stopped];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("an unproven root still blocks deletion");

    assert_eq!(requests.len(), 3, "{requests:?}");
    let [first, second, third] = requests.as_slice() else {
        panic!("the cleanup must issue exactly three requests: {requests:?}");
    };
    assert!(first.starts_with("GET "), "{first:?}");
    assert!(
        second.starts_with("POST /instance/v1/zones/zone/servers/srv-1/action "),
        "the retained running server must be powered off: {second:?}"
    );
    assert!(
        second.contains(r#""action":"poweroff""#) || second.contains(r#""action": "poweroff""#),
        "the action must request poweroff: {second:?}"
    );
    assert!(third.starts_with("GET "), "{third:?}");
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE ")),
        "powering off must not delete the retained server: {requests:?}"
    );
    assert!(
        failure.residual.iter().any(|residual| {
            residual.resource.id() == "srv-1"
                && residual.resource.zone() == "zone"
                && residual
                    .cause
                    .contains("retained while the create-time root volume is unproven")
        }),
        "the blocked server must be named with its zone: {failure:?}"
    );
    Ok(())
}
