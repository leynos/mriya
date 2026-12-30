//! Run-identity reconciliation for ambiguous creates.
//!
//! These tests drive `reconcile_created_server` with a production run identity
//! against the loopback stub, covering an adopted server, a stopped run with no
//! server, the allocation-tag fallback, and lookup and re-read failures.

use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Result, ensure};
use rstest::rstest;
use uuid::Uuid;

use super::{
    backend_fixture,
    http_stub::{Reply, with_stub},
    reconcile_stopped::{
        empty_server_page,
        identity,
        listed_server,
        read_server,
        scope,
        server_page,
        tag,
    },
};
use crate::{
    run_control::{RunControl, StopReason},
    scaleway::{
        RunIdentity,
        ScalewayBackend,
        ScalewayBackendError,
        lifecycle::reconcile_create::{ReconcileTarget, reconcile_created_server},
    },
};

/// Runs `reconcile_created_server` with a production identity against the stub.
async fn run_reconcile_identity(
    backend: ScalewayBackend,
    replies: Vec<Reply>,
) -> Result<(Result<String, ScalewayBackendError>, Vec<String>)> {
    let run_identity = identity();
    let tag = tag();
    let scope = scope();
    let (result, requests) = with_stub(backend, replies, async |stub| {
        let target = ReconcileTarget {
            tag: &tag,
            scope: &scope,
            run_identity: Some(&run_identity),
            detail: String::from("create response lost"),
        };
        reconcile_created_server(stub, stub, target)
            .await
            .map(|server| server.id)
    })
    .await?;
    Ok((result, requests))
}

/// A run-tagged reconciliation adopts the server it listed by run tag.
#[rstest]
#[tokio::test]
async fn a_run_identity_reconciliation_adopts_the_server(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let run_identity = identity();
    let replies = vec![
        server_page(&serde_json::json!([listed_server(
            "srv-run",
            run_identity.run_tag()
        )])),
        empty_server_page(),
        read_server("srv-run"),
    ];

    let control = RunControl::new();
    let backend = backend_fixture.with_run_control(control.clone());
    let (result, requests) = run_reconcile_identity(backend, replies).await?;

    assert_eq!(result.expect("the server should reconcile"), "srv-run");
    assert_eq!(requests.len(), 3, "{requests:?}");
    let listing = requests.first().expect("a listing request is recorded");
    ensure!(
        listing.contains(&format!("tags={}", run_identity.run_tag())),
        "{requests:?}"
    );
    ensure!(
        control
            .known_resources()
            .iter()
            .any(|resource| resource.kind == "instance" && resource.id == "srv-run"),
        "the reconciliation command must record the recovered server: {:?}",
        control.known_resources()
    );
    Ok(())
}

/// A stopped run that finds no server reports why the allocation is unresolved.
#[rstest]
#[tokio::test]
async fn a_stopped_run_missing_server_reports_the_stop(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let control = RunControl::new();
    let _recorded = control.request_stop(StopReason::Interrupted);
    let backend = backend_fixture.with_run_control(control);

    let (result, requests) = run_reconcile_identity(backend, vec![empty_server_page()]).await?;

    let error = result.expect_err("a stopped run with no server is unknown");
    assert!(
        matches!(
            &error,
            ScalewayBackendError::AllocationOutcomeUnknown { detail, .. }
                if detail.contains("run was stopped before the create could be reconciled")
        ),
        "{error:?}"
    );
    assert_eq!(requests.len(), 1, "{requests:?}");
    Ok(())
}

/// An active run whose exact-tag lookup finds nothing and whose fallback
/// reconciliation window has already closed reports an unknown outcome.
#[rstest]
#[tokio::test]
async fn an_active_run_with_a_closed_reconciliation_window_is_unknown(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    backend_fixture.wait_timeout = Duration::ZERO;
    let run_identity = identity();

    let (result, requests) =
        run_reconcile_identity(backend_fixture, vec![empty_server_page()]).await?;

    let error = result.expect_err("an unresolved fallback is unknown");
    assert!(
        matches!(
            &error,
            ScalewayBackendError::AllocationOutcomeUnknown { detail, .. }
                if detail.contains("create response lost")
        ),
        "{error:?}"
    );
    assert_eq!(requests.len(), 1, "{requests:?}");
    let listing = requests.first().expect("a listing request is recorded");
    ensure!(
        listing.contains(&format!("tags={}", run_identity.run_tag())),
        "{requests:?}"
    );
    Ok(())
}

/// A failed exact-tag lookup reports reconciliation failure.
#[rstest]
#[tokio::test]
async fn a_run_identity_lookup_failure_is_unknown(backend_fixture: ScalewayBackend) -> Result<()> {
    let (result, _requests) = run_reconcile_identity(
        backend_fixture,
        vec![Reply::new(500, String::from(r#"{"message":"boom"}"#))],
    )
    .await?;

    let error = result.expect_err("a lookup failure is unknown");
    assert!(
        matches!(
            &error,
            ScalewayBackendError::AllocationOutcomeUnknown { detail, .. }
                if detail.contains("reconciliation failed")
        ),
        "{error:?}"
    );
    Ok(())
}

/// A failed re-read of a run-tag match reports an unknown allocation naming
/// the server.
#[rstest]
#[tokio::test]
async fn a_run_identity_unreadable_server_is_unknown(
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

    let (result, _requests) = run_reconcile_identity(backend_fixture, replies).await?;

    let error = result.expect_err("an unreadable reconciled server is unknown");
    assert!(
        matches!(
            &error,
            ScalewayBackendError::AllocationOutcomeUnknown { detail, .. }
                if detail.contains("reconciled server srv-run could not be read")
        ),
        "{error:?}"
    );
    Ok(())
}

/// A re-read naming another server is rejected as an identity mismatch.
#[rstest]
#[tokio::test]
async fn a_run_identity_re_read_mismatch_is_unknown(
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

    let (result, _requests) = run_reconcile_identity(backend_fixture, replies).await?;

    let Err(error) = result else {
        panic!("a mismatched re-read is unknown");
    };
    assert!(
        matches!(
            &error,
            ScalewayBackendError::AllocationOutcomeUnknown { detail, .. }
                if detail.contains("re-read server did not match")
        ),
        "{error:?}"
    );
    Ok(())
}

/// The exact run-identity query is a pure read: it must not record the found
/// server in the run inventory; the command caller records it instead.
#[rstest]
#[tokio::test]
async fn identity_query_leaves_the_run_inventory_unchanged(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let control = RunControl::new();
    let backend = backend_fixture.with_run_control(control.clone());
    let run_identity =
        RunIdentity::with_run_id(Uuid::from_u128(12), UNIX_EPOCH + Duration::from_secs(4_000))?;
    let scope = scope();
    let replies = vec![
        server_page(&serde_json::json!([listed_server(
            "srv-id",
            run_identity.run_tag()
        )])),
        empty_server_page(),
    ];
    let (result, _) = with_stub(backend, replies, async |stub| {
        stub.find_server_by_identity(&run_identity, &scope)
            .await
            .map(|server| server.map(|found| found.id))
    })
    .await?;
    let found = result?;
    ensure!(
        found.as_deref() == Some("srv-id"),
        "the identity query must return the tagged server, got {found:?}"
    );
    let resources = control.known_resources();
    ensure!(
        resources.is_empty(),
        "the identity query must not record resources: {resources:?}"
    );
    Ok(())
}
