//! Create-time root provenance when an ambiguous create is reconciled by tag.
//!
//! A server recovered by allocation tag was not read from the create response,
//! so its later attachment map is not create-time evidence. These loopback
//! cases pin that a replacement volume occupying slot zero is never recorded as
//! owned, and that cleanup preserves it while removing the server.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    base_request,
    cleanup_flow::{NO_SERVERS, cleanup_with},
    http_stub::{Reply, with_stub},
    instances::local_plan,
    resolved_boot,
    test_ledger,
};
use crate::ownership::{Disposition, ResourceKind, ResourceLedger};

/// A listing page naming `id` with `tag` in the ledger's scope.
fn listing_page(tag: &str, id: &str) -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "servers": [{
                "id": id,
                "zone": "zone",
                "project": "proj",
                "state": "stopped",
                "tags": [tag],
            }]
        })
        .to_string(),
    )
}

/// The empty server listing that ends tag pagination.
fn empty_page() -> Reply { Reply::new(200, r#"{"servers":[]}"#) }

/// A reconciled server whose slot-zero volume is a replacement root.
fn server_with_replacement(id: &str) -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "server": {
                "id": id,
                "zone": "zone",
                "project": "proj",
                "state": "stopped",
                "allowed_actions": ["poweron"],
                "volumes": {
                    "0": {
                        "id": "vol-replacement",
                        "size": 20_000_000_000_u64,
                        "volume_type": "l_ssd",
                        "boot": true
                    }
                }
            }
        })
        .to_string(),
    )
}

/// The same server surfaced through cleanup presence reads.
const SERVER_WITH_REPLACEMENT: &str = concat!(
    r#"{"server":{"id":"srv-reconciled","zone":"zone","project":"proj","state":"stopped","#,
    r#""tags":[],"allowed_actions":[],"volumes":{"#,
    r#""0":{"id":"vol-replacement","volume_type":"l_ssd","zone":"zone"}}}}"#,
);

/// The server after the replacement was detached.
const SERVER_WITHOUT_VOLUMES: &str = concat!(
    r#"{"server":{"id":"srv-reconciled","zone":"zone","project":"proj","state":"stopped","#,
    r#""tags":[],"allowed_actions":[],"volumes":{}}}"#,
);

/// The preserved replacement volume, reported detached.
const REPLACEMENT_VOLUME: &str =
    r#"{"volume":{"id":"vol-replacement","volume_type":"l_ssd","zone":"zone"}}"#;

/// Runs cleanup for the reconciled server and checks the replacement survives.
async fn clean_reconciled_server(ledger: &ResourceLedger) -> Result<()> {
    let cleanup_replies = vec![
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
    let (cleaned, cleanup_requests) =
        cleanup_with(backend_fixture(), ledger, cleanup_replies).await?;
    let report = cleaned.expect("the server is removed and the replacement preserved");

    assert!(
        report
            .preserved
            .iter()
            .any(|resource| resource.id() == "vol-replacement"),
        "the replacement root must be preserved: {report:?}"
    );
    assert!(
        !cleanup_requests
            .iter()
            .any(|request| request.starts_with("DELETE ") && request.contains("/volumes/")),
        "the replacement volume must not be deleted: {cleanup_requests:?}"
    );
    Ok(())
}

/// Scenario: a 502 create is reconciled by tag and the re-read reports a
/// replacement volume in slot zero.
///
/// Invariant: the server is recorded without inventing root ownership or
/// create-time evidence, and cleanup detaches and preserves the replacement
/// instead of deleting it.
#[rstest]
#[tokio::test]
async fn a_reconciled_create_does_not_claim_a_replacement_root() -> Result<()> {
    let ledger = test_ledger();
    let tag = ledger.tag().as_str().to_owned();
    let create_replies = vec![
        Reply::new(502, r#"{"message":"bad gateway"}"#),
        listing_page(&tag, "srv-reconciled"),
        empty_page(),
        server_with_replacement("srv-reconciled"),
        Reply::new(202, "{}"),
    ];

    let (result, requests) = with_stub(backend_fixture(), create_replies, async |backend| {
        backend
            .create_with_resolved_image(
                &base_request(),
                &resolved_boot("img-test", &local_plan()),
                &ledger,
            )
            .await
    })
    .await?;
    let handle = result.expect("the reconciled server finishes");
    assert_eq!(handle.id, "srv-reconciled");
    assert_eq!(ledger.reported_root_id(), None);
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-replacement")
            .is_none()
            && ledger
                .find(ResourceKind::BlockVolume, "vol-replacement")
                .is_none(),
        "a reconciled listing must not record its slot-zero volume: {requests:?}"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::Server, "srv-reconciled")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned)
    );

    clean_reconciled_server(&ledger).await
}
