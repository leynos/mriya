//! The cleanup hand-off for a create response that cannot be decoded.
//!
//! Decoding itself is pure and tested in `decode.rs`; this module exercises
//! the side effect safety requires: recording a server whose identifier
//! survived an unreadable body, deleting it, and confirming absence with an
//! identity-checked read before reporting the allocation settled.

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    create_flow_recovery::verified_absent,
    decode::request,
    http_stub::{Reply, server_read_with_root, with_stub},
};
use crate::{
    ownership::ResourceKind,
    scaleway::{
        ScalewayBackend,
        ScalewayBackendError,
        lifecycle::{create::CreatedServer, create_response::CreateRecovery},
    },
};

/// The recovered server the cleanup cases address.
fn recovered_server() -> Result<CreatedServer> {
    serde_json::from_value(serde_json::json!({"id": "srv-9", "state": "stopped"}))
        .context("the recovered-server fixture should decode")
}

/// Scenario: a 2xx body that cannot be decoded but still names its server.
///
/// Invariant: the server is recorded before the delete, a successful delete is
/// verified with an identity-checked read, and a failed delete leaves the
/// outcome unknown instead of claiming the server gone.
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
    let mut replies = vec![
        server_read_with_root("srv-9", "zone", "vol-srv-9-root"),
        delete,
    ];
    if !expect_unknown {
        replies.extend(verified_absent());
    }
    let server = recovered_server()?;
    let request = request();
    let tag = ledger.tag();
    let scope = ledger.scope();
    let recovery = CreateRecovery {
        request: &request,
        tag: &tag,
        scope: &scope,
        ledger: &ledger,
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
        Some(crate::ownership::Disposition::Owned),
        "the discovered root must be recorded as owned"
    );

    if expect_unknown {
        assert!(
            matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
            "{error:?}"
        );
        assert_eq!(requests.len(), 2, "no verification follows a failed delete");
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
        assert_eq!(
            requests.len(),
            4,
            "discovery, delete, and identity-checked absence run"
        );
        let captured = requests.get(1).context("delete request missing")?;
        assert!(
            captured.starts_with("DELETE /instance/v1/zones/zone/servers/srv-9 "),
            "{captured}"
        );
        assert!(
            requests
                .get(3)
                .is_some_and(|listed| listed.starts_with("GET ")),
            "{requests:?}"
        );
    }
    Ok(())
}
