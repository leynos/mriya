//! Recording volumes first observed by the teardown refresh.
//!
//! A presence read that omits the attachment map classifies no volumes. The
//! teardown refresh that follows can then report a boot volume the ledger has
//! never seen. If the refresh discards that server, the detach step treats the
//! volume as preserved, detaches it, and the server delete proceeds with no
//! later pass able to find the allocation. These cases pin the classification
//! that must happen before the detach set is built, and the refusal that stops
//! the pass when classification cannot decide.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_flow::{NO_SERVERS, NO_VOLUMES, cleanup_with},
    http_stub::Reply,
};
use crate::{
    ownership::{AllocationScope, Disposition, ResourceKind, ResourceLedger, ResourceRef},
    scaleway::ScalewayBackend,
};

/// A server whose response omits the attachment map entirely.
const SERVER_WITHOUT_MAP: &str = concat!(
    r#"{"server":{"id":"srv-1","zone":"zone","project":"proj","state":"stopped","#,
    r#""tags":[],"allowed_actions":[]}}"#,
);

/// The same server refreshed, now reporting an unrecorded boot volume.
const SERVER_WITH_UNRECORDED_ROOT: &str = concat!(
    r#"{"server":{"id":"srv-1","zone":"zone","project":"proj","state":"stopped","#,
    r#""tags":[],"allowed_actions":[],"volumes":{"#,
    r#""0":{"id":"vol-new","volume_type":"l_ssd","zone":"zone"}}}}"#,
);

/// The unrecorded boot volume, reported detached by the Instances API.
const NEW_ROOT_VOLUME: &str = r#"{"volume":{"id":"vol-new","volume_type":"l_ssd","zone":"zone"}}"#;

/// A ledger owning only the server, as when the root family was unresolved at
/// create time, so the create response recorded the server and its root
/// identifier without a volume entry.
///
/// The recorded root identifier proves the refresh's unrecorded slot-zero
/// volume is this run's allocation.
fn server_only_ledger() -> ResourceLedger {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
    ledger
        .record(ResourceRef::server("srv-1", "zone"), Disposition::Owned)
        .expect("the in-memory ledger persists");
    ledger
        .record_creation_durable(Vec::new(), Some("vol-new"))
        .expect("the in-memory ledger persists");
    ledger
}

/// Scenario: the presence read omits the map and the refresh reports the root.
///
/// Invariant: the refreshed boot volume is recorded as owned before the detach
/// set is built, so it is not detached as preserved and the volume pass deletes
/// it after the server.
#[rstest]
#[tokio::test]
async fn a_refresh_only_boot_volume_is_recorded_before_detachment(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = server_only_ledger();
    let replies = vec![
        // The reported root resolves through both presence reads before the
        // server teardown begins.
        Reply::new(200, NEW_ROOT_VOLUME),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, SERVER_WITHOUT_MAP),
        Reply::new(200, SERVER_WITH_UNRECORDED_ROOT),
        Reply::new(200, SERVER_WITH_UNRECORDED_ROOT),
        Reply::new(200, SERVER_WITH_UNRECORDED_ROOT),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
        Reply::new(200, NEW_ROOT_VOLUME),
        Reply::new(204, ""),
        Reply::new(404, "gone"),
        // The Instances API is read once per volume type when absence is
        // confirmed by a listing.
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("the boot volume is recorded and deleted");

    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-new")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "the refresh-only boot volume must be recorded as owned"
    );
    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-1", "zone"))
            && report
                .removed
                .contains(&ResourceRef::instance_volume("vol-new", "zone")),
        "both the server and its recorded boot volume must be removed: {report:?}"
    );
    assert!(
        !requests.iter().any(|request| request.starts_with("PATCH ")),
        "an owned boot volume is not detached: {requests:?}"
    );
    Ok(())
}

/// Scenario: the reported refresh-only root's family cannot be resolved.
///
/// Invariant: the root is resolved before any server teardown, so the failed
/// presence read keeps the allocation unknown and stops the pass before any
/// detach or delete can act on a volume no record names.
#[rstest]
#[tokio::test]
async fn an_unresolved_refresh_only_root_stops_before_deletion(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = server_only_ledger();
    let replies = vec![
        Reply::new(403, "denied"),
        Reply::new(200, SERVER_WITHOUT_MAP),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("an unresolved reported root cannot be left behind");

    assert!(
        failure.causes.iter().any(|cause| {
            cause.contains("reported root volume vol-new")
                && cause.contains("could not be resolved")
        }),
        "{failure:?}"
    );
    assert!(
        ledger.has_unknown_outcome(),
        "the unresolved root must keep the journal unknown"
    );
    assert!(
        !requests.iter().any(|request| request.starts_with("PATCH ")),
        "nothing is detached before the root resolves: {requests:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE /instance/v1/zones/zone/servers/")),
        "the server must not be deleted: {requests:?}"
    );
    Ok(())
}
