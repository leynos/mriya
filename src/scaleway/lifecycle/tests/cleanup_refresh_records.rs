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
    ownership::{
        AllocationScope,
        AllocationTag,
        Disposition,
        ResourceKind,
        ResourceLedger,
        ResourceRef,
    },
    scaleway::ScalewayBackend,
};

/// Allocation tag the server-only ledger uses; the server fixtures carry it.
const LEDGER_TAG: &str = "mriya-alloc-refresh";

/// A server whose response omits the attachment map entirely.
const SERVER_WITHOUT_MAP: &str = concat!(
    r#"{"server":{"id":"srv-1","zone":"zone","project":"proj","state":"stopped","#,
    r#""tags":["mriya-alloc-refresh"],"allowed_actions":[]}}"#,
);

/// The same server refreshed, now reporting an unrecorded boot volume.
const SERVER_WITH_UNRECORDED_ROOT: &str = concat!(
    r#"{"server":{"id":"srv-1","zone":"zone","project":"proj","state":"stopped","#,
    r#""tags":["mriya-alloc-refresh"],"allowed_actions":[],"volumes":{"#,
    r#""0":{"id":"vol-new","volume_type":"l_ssd","zone":"zone"}}}}"#,
);

/// The unrecorded boot volume, reported detached by the Instances API.
const NEW_ROOT_VOLUME: &str = r#"{"volume":{"id":"vol-new","volume_type":"l_ssd","zone":"zone"}}"#;

/// The refreshed boot volume whose response omits `volume_type`.
const SERVER_WITH_UNTYPED_ROOT: &str = concat!(
    r#"{"server":{"id":"srv-1","zone":"zone","project":"proj","state":"stopped","#,
    r#""tags":["mriya-alloc-refresh"],"allowed_actions":[],"volumes":{"#,
    r#""0":{"id":"vol-new","zone":"zone"}}}}"#,
);

/// A ledger owning only the server, as a crash before the root record leaves.
///
/// Its tag matches the server fixtures, so the refresh's unrecorded root is
/// reconciled by the allocation tag when the root entry was lost.
fn server_only_ledger() -> ResourceLedger {
    let ledger = ResourceLedger::with_tag(
        AllocationScope::new("zone", "proj"),
        AllocationTag::parse(LEDGER_TAG).expect("the fixture tag is valid"),
        None,
    );
    ledger
        .record(ResourceRef::server("srv-1", "zone"), Disposition::Owned)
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

/// Scenario: the refresh-only boot volume's family cannot be resolved.
///
/// Invariant: classification fails before the detach set is built, so the pass
/// stops with the server still present rather than detaching and then deleting
/// a volume no record names.
#[rstest]
#[tokio::test]
async fn an_unresolved_refresh_only_root_stops_before_deletion(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = server_only_ledger();
    let replies = vec![
        Reply::new(200, SERVER_WITHOUT_MAP),
        Reply::new(200, SERVER_WITH_UNTYPED_ROOT),
        Reply::new(403, "denied"),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let failure = result.expect_err("an unrecorded boot volume cannot be left behind");

    assert!(
        failure.residual.iter().any(|residual| {
            residual.resource.id() == "srv-1"
                && residual
                    .cause
                    .contains("could not be recorded before detach")
        }),
        "{failure:?}"
    );
    assert!(
        !requests.iter().any(|request| request.starts_with("PATCH ")),
        "nothing is detached before the volume is recorded: {requests:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("DELETE /instance/v1/zones/zone/servers/")),
        "the server must not be deleted: {requests:?}"
    );
    Ok(())
}
