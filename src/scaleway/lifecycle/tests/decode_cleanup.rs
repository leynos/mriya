//! The cleanup hand-off for a create response that cannot be decoded.
//!
//! Decoding itself is pure and tested in `decode.rs`; this module exercises
//! the side effect safety requires: recording a server whose identifier
//! survived an unreadable body, deleting it only when its create-time root is
//! proven, and keeping an unproven allocation unresolved instead of deleting
//! the route to a root this client cannot identify.

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    create_flow_recovery::verified_absent,
    decode::request,
    http_stub::{Reply, with_stub},
};
use crate::{
    ownership::{Disposition, ResourceKind},
    scaleway::{
        ScalewayBackend,
        ScalewayBackendError,
        lifecycle::{create::CreatedServer, create_response::CreateRecovery},
    },
};

/// The recovered server the cleanup cases address, carrying the root its
/// create response reported.
fn recovered_server_with_root() -> Result<CreatedServer> {
    let mut server: CreatedServer = serde_json::from_value(serde_json::json!({
        "id": "srv-9",
        "state": "stopped",
        "volumes": {
            "0": {"id": "vol-srv-9-root", "volume_type": "l_ssd", "boot": true}
        }
    }))
    .context("the recovered-server fixture should decode")?;
    server.from_create_response = true;
    Ok(server)
}

/// A recovered server whose create response carried no usable root volume.
fn recovered_server_without_root() -> Result<CreatedServer> {
    let mut server: CreatedServer =
        serde_json::from_value(serde_json::json!({"id": "srv-9", "state": "stopped"}))
            .context("the recovered-server fixture should decode")?;
    server.from_create_response = true;
    Ok(server)
}

/// Scenario: a 2xx body that cannot be decoded but still names its server and
/// its create-time root.
///
/// Invariant: the server and root are recorded before the delete, a successful
/// delete is verified with an identity-checked read, and a failed delete
/// leaves the outcome unknown instead of claiming the server gone.
#[rstest]
#[case::successful_delete(204, false)]
#[case::failed_delete(500, true)]
#[tokio::test]
async fn cleanup_records_then_deletes_the_recoverable_server(
    backend_fixture: ScalewayBackend,
    #[case] status: u16,
    #[case] expect_unknown: bool,
) -> Result<()> {
    let ledger = super::test_ledger();
    let delete = Reply::new(
        status,
        if status == 500 {
            String::from(r#"{"message":"boom"}"#)
        } else {
            String::new()
        },
    );
    let mut replies = vec![delete];
    if !expect_unknown {
        replies.extend(verified_absent());
    }
    let server = recovered_server_with_root()?;
    let request = request();
    let tag = ledger.tag();
    let scope = ledger.scope();
    let recovery = CreateRecovery {
        request: &request,
        tag: &tag,
        scope: &scope,
        ledger: &ledger,
        run_identity: None,
    };

    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        Ok::<_, ScalewayBackendError>(
            backend
                .clean_up_unreadable_create(&recovery, &server, "bad field")
                .await,
        )
    })
    .await?;

    let error = result.expect("cleanup reports the error through its return value");
    assert!(
        ledger.find(ResourceKind::Server, "srv-9").is_some(),
        "the recovered server must be recorded before rollback"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-srv-9-root")
            .map(|entry| entry.disposition),
        Some(Disposition::Owned),
        "the create-time root must be recorded as owned"
    );

    if expect_unknown {
        assert!(
            matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
            "{error:?}"
        );
        assert_eq!(requests.len(), 1, "no verification follows a failed delete");
        assert!(ledger.has_unknown_outcome());
    } else {
        let ScalewayBackendError::UnreadableCreateResponse(details) = &error else {
            panic!("expected an unreadable-response failure, got {error:?}");
        };
        assert_eq!(details.server_id, "srv-9");
        assert_eq!(details.zone, "zone");
        assert_eq!(details.message, "bad field");
        assert!(
            details.teardown_failure.is_none(),
            "a verified rollback has no teardown failure: {:?}",
            details.teardown_failure
        );
        assert_eq!(requests.len(), 3, "delete and identity-checked absence run");
        let captured = requests.first().context("delete request missing")?;
        assert!(
            captured.starts_with("DELETE /instance/v1/zones/zone/servers/srv-9 "),
            "{captured}"
        );
        assert!(
            requests
                .get(2)
                .is_some_and(|listed| listed.starts_with("GET ")),
            "{requests:?}"
        );
    }
    Ok(())
}

/// Scenario: the create response did not report a root volume, and a later
/// teardown read reports either an empty attachment map or a replacement
/// volume in slot zero.
///
/// Invariant: the refreshed map is not create-time evidence. The server stays
/// recorded for recovery, the replacement is never recorded as owned, no
/// DELETE is sent, and the allocation remains unresolved.
#[rstest]
#[case::empty_refreshed_map(
    r#"{"server":{"id":"srv-9","zone":"zone","project":"proj","state":"stopped","volumes":{}}}"#,
    "the refreshed attachment map is empty"
)]
#[case::replaced_root(
    r#"{"server":{"id":"srv-9","zone":"zone","project":"proj","state":"stopped","volumes":{"0":{"id":"vol-replacement-root","volume_type":"l_ssd","zone":"zone"}}}}"#,
    "the refreshed attachment map cannot prove the create-time root"
)]
#[tokio::test]
async fn an_unproven_root_keeps_the_server_and_the_allocation_unresolved(
    backend_fixture: ScalewayBackend,
    #[case] refreshed_body: &str,
    #[case] expected_detail: &str,
) -> Result<()> {
    let ledger = super::test_ledger();
    let server = recovered_server_without_root()?;
    let request = request();
    let tag = ledger.tag();
    let scope = ledger.scope();
    let recovery = CreateRecovery {
        request: &request,
        tag: &tag,
        scope: &scope,
        ledger: &ledger,
        run_identity: None,
    };
    let replies = vec![Reply::new(200, String::from(refreshed_body))];

    let (result, requests) = with_stub(backend_fixture, replies, async |backend| {
        Ok::<_, ScalewayBackendError>(
            backend
                .clean_up_unreadable_create(&recovery, &server, "bad field")
                .await,
        )
    })
    .await?;

    let error = result.expect("cleanup reports the error through its return value");
    let ScalewayBackendError::AllocationOutcomeUnknown { detail, .. } = &error else {
        panic!("expected an unknown allocation outcome, got {error:?}");
    };
    assert!(detail.contains(expected_detail), "{detail}");
    assert!(
        ledger.find(ResourceKind::Server, "srv-9").is_some(),
        "the server route must remain recorded for recovery"
    );
    assert!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-replacement-root")
            .is_none(),
        "a replacement volume must never be recorded as the created root"
    );
    assert!(
        ledger.reported_root_id().is_none(),
        "a refreshed map must not become reported create-time evidence"
    );
    assert!(ledger.has_unknown_outcome());
    assert!(
        ledger.has_unproven_root(),
        "the unproven create-time root must be recorded durably for cleanup"
    );
    assert_eq!(
        requests.len(),
        1,
        "only the teardown read runs: {requests:?}"
    );
    assert!(
        requests
            .first()
            .is_some_and(|captured| captured.starts_with("GET ")),
        "{requests:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|captured| captured.starts_with("DELETE ")),
        "an unproven root must not delete the server: {requests:?}"
    );
    Ok(())
}
