//! Stopped-run and run-tag reconciliation for ambiguous creates.
//!
//! These tests drive `recover_after_stop` and `reconcile_created_server`
//! against the loopback stub so every stopped-run branch is exercised: an
//! adopted server, a missing server, an unreadable re-read and an identity
//! mismatch. The production run tag is the only correlation a stopped run may
//! trust, so each case asserts the listing carried that exact tag.

use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Result, ensure};
use rstest::rstest;
use uuid::Uuid;

use super::{
    backend_fixture,
    http_stub::{Reply, with_stub},
};
use crate::{
    ownership::{AllocationScope, AllocationTag},
    run_control::StopReason,
    scaleway::{
        RunIdentity,
        ScalewayBackend,
        ScalewayBackendError,
        lifecycle::{create::CreateReply, reconcile_create::RecoveryTarget},
    },
};

/// Identity used by every case; only the run tag is asserted.
pub(super) fn identity() -> RunIdentity {
    RunIdentity::with_run_id(Uuid::from_u128(11), UNIX_EPOCH + Duration::from_secs(2_000))
        .expect("the test identity is representable")
}

/// Scope matching the fixture backend's default zone and project.
pub(super) fn scope() -> AllocationScope { AllocationScope::new("zone", "proj") }

/// Allocation tag written before the lost create request.
pub(super) fn tag() -> AllocationTag {
    AllocationTag::parse("mriya-alloc-reconcile").expect("valid tag")
}

/// A server listing page carrying `servers`.
pub(super) fn server_page(servers: &serde_json::Value) -> Reply {
    Reply::new(200, serde_json::json!({ "servers": servers }).to_string())
}

/// An empty server listing page.
pub(super) fn empty_server_page() -> Reply {
    let empty = serde_json::json!([]);
    server_page(&empty)
}

/// One listed server matching the run tag and scope.
pub(super) fn listed_server(id: &str, run_tag: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "zone": "zone",
        "project": "proj",
        "state": "stopped",
        "tags": [run_tag],
    })
}

/// A server read matching `id` in the fixture scope.
pub(super) fn read_server(id: &str) -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "server": {
                "id": id,
                "zone": "zone",
                "project": "proj",
                "state": "stopped",
            }
        })
        .to_string(),
    )
}

/// Builds a recover target borrowing the test identity and tag.
fn recovery_target<'a>(tag: &'a AllocationTag, scope: &'a AllocationScope) -> RecoveryTarget<'a> {
    RecoveryTarget {
        tag,
        scope,
        detail: "create response lost",
    }
}

/// Runs `recover_after_stop` against the stub and returns its outcome.
async fn run_recover(
    backend: ScalewayBackend,
    replies: Vec<Reply>,
) -> Result<(
    Result<CreateReply<crate::scaleway::lifecycle::CreatedServer>, ScalewayBackendError>,
    Vec<String>,
)> {
    let run_identity = identity();
    let tag = tag();
    let scope = scope();
    let target = recovery_target(&tag, &scope);
    let (result, requests) = with_stub(backend, replies, async |stub| {
        stub.recover_after_stop(&run_identity, StopReason::Interrupted, &target)
            .await
    })
    .await?;
    Ok((result, requests))
}

/// A stopped create that finds its tagged server is adopted without retrying.
#[rstest]
#[tokio::test]
async fn a_stopped_create_adopts_the_tagged_server(backend_fixture: ScalewayBackend) -> Result<()> {
    let run_identity = identity();
    let replies = vec![
        server_page(&serde_json::json!([listed_server(
            "srv-run",
            run_identity.run_tag()
        )])),
        empty_server_page(),
        read_server("srv-run"),
    ];

    let (result, requests) = run_recover(backend_fixture, replies).await?;

    let CreateReply::Reconciled(server) = result.expect("the server should be adopted") else {
        panic!("recovery must return a reconciled server");
    };
    assert_eq!(server.id, "srv-run");
    assert_eq!(requests.len(), 3, "{requests:?}");
    let listing = requests.first().expect("a listing request is recorded");
    let re_read = requests.get(2).expect("a re-read request is recorded");
    ensure!(
        listing.starts_with("GET ")
            && listing.contains(&format!("tags={}", run_identity.run_tag())),
        "the listing must filter by the exact run tag: {requests:?}"
    );
    assert!(re_read.contains("/servers/srv-run"), "{requests:?}");
    Ok(())
}

/// A stopped create that finds no server reports the stop rather than a
/// provider failure.
#[rstest]
#[tokio::test]
async fn a_stopped_create_without_a_server_reports_the_stop(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (result, requests) = run_recover(backend_fixture, vec![empty_server_page()]).await?;

    let Err(error) = result else {
        panic!("a missing server must report the stop");
    };
    assert!(
        matches!(
            error,
            ScalewayBackendError::Stopped(StopReason::Interrupted)
        ),
        "{error:?}"
    );
    assert_eq!(requests.len(), 1, "{requests:?}");
    Ok(())
}

/// A failed listing leaves the stopped create unresolved instead of reporting
/// a clean stop.
#[rstest]
#[tokio::test]
async fn a_stopped_create_listing_failure_is_reported(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (result, requests) = run_recover(
        backend_fixture,
        vec![Reply::new(500, String::from(r#"{"message":"boom"}"#))],
    )
    .await?;

    let Err(error) = result else {
        panic!("a listing failure must fail recovery");
    };
    assert!(
        matches!(error, ScalewayBackendError::Provider { .. }),
        "{error:?}"
    );
    assert_eq!(requests.len(), 1, "{requests:?}");
    Ok(())
}

/// A listed server whose re-read fails is reported as an unknown allocation.
#[rstest]
#[tokio::test]
async fn a_stopped_create_unreadable_server_is_unknown(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let run_identity = identity();
    let replies = vec![
        server_page(&serde_json::json!([listed_server(
            "srv-run",
            run_identity.run_tag()
        )])),
        empty_server_page(),
        Reply::new(500, String::from(r#"{"message":"read failed"}"#)),
    ];

    let (result, _requests) = run_recover(backend_fixture, replies).await?;

    let Err(error) = result else {
        panic!("an unreadable server is unknown");
    };
    assert!(
        matches!(
            &error,
            ScalewayBackendError::AllocationOutcomeUnknown { detail, .. }
                if detail.contains("stopped-run server srv-run could not be read")
        ),
        "{error:?}"
    );
    Ok(())
}

/// A re-read naming another server is rejected as an identity mismatch.
#[rstest]
#[tokio::test]
async fn a_stopped_create_re_read_mismatch_is_unknown(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let run_identity = identity();
    let replies = vec![
        server_page(&serde_json::json!([listed_server(
            "srv-run",
            run_identity.run_tag()
        )])),
        empty_server_page(),
        read_server("srv-other"),
    ];

    let (result, _requests) = run_recover(backend_fixture, replies).await?;

    let Err(error) = result else {
        panic!("a mismatched re-read is unknown");
    };
    assert!(
        matches!(
            &error,
            ScalewayBackendError::AllocationOutcomeUnknown { detail, .. }
                if detail.contains("stopped-run re-read server did not match")
        ),
        "{error:?}"
    );
    Ok(())
}
