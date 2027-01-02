//! Cancellation while a create response is ambiguous.
//!
//! The create request is applied by the provider and its response is lost. A
//! stop recorded while the response is missing must reconcile the server by
//! its exact production run tag, adopt the handle for teardown, and never send
//! a second create.

use std::time::{Duration, UNIX_EPOCH};

use anyhow::Result;
use rstest::rstest;
use uuid::Uuid;

use super::{
    backend_fixture,
    create_flow::{request, request_ledger},
    fake_api::FakeApi,
};
use crate::{
    backend::Backend,
    ownership::ResourceKind,
    run_control::{RunControl, StopReason},
    scaleway::{RunIdentity, ScalewayBackend},
};

/// Builds a backend pointed at `api` with a production identity and control.
fn harness_backend(api: &FakeApi, control: RunControl) -> (ScalewayBackend, RunIdentity) {
    let identity =
        RunIdentity::with_run_id(Uuid::from_u128(7), UNIX_EPOCH + Duration::from_secs(2_000))
            .expect("the test identity is representable");
    let mut base = backend_fixture();
    base.instance_api_base = String::from(api.instance_base());
    base.block_api_base = String::from(api.block_base());
    let backend = base
        .with_run_identity(identity.clone())
        .with_run_control(control);
    (backend, identity)
}

/// Waits until the fake has observed the server create request.
async fn wait_for_create_request(api: &FakeApi) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let observed = api
                .lock()
                .requests
                .iter()
                .any(|line| line.starts_with("POST ") && line.ends_with("/servers"));
            if observed {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the create request must reach the provider");
}

/// A stop recorded while the create response is lost reconciles the tagged
/// server once, reports the allocation unknown because its create-time root is
/// unproven, and leaves cleanup unable to delete that server.
#[rstest]
#[tokio::test]
async fn a_stopped_create_with_a_lost_response_is_reconciled_by_run_tag() -> Result<()> {
    let api = FakeApi::start().await?;
    api.configure(|knobs| {
        knobs.drop_create_response = true;
        knobs.delay_drop_response = Some(Duration::from_millis(100));
        knobs.block_volume_survives_server_delete = true;
        knobs.dynamic_ip_survives_server_delete = true;
    });
    let control = RunControl::new();
    let (backend, identity) = harness_backend(&api, control.clone());
    let ledger = request_ledger();
    let request = request();

    let create = backend.create(&request, &ledger);
    tokio::pin!(create);
    let stop = async {
        wait_for_create_request(&api).await;
        let _recorded = control.request_stop(StopReason::Interrupted);
    };
    let result = tokio::select! {
        res = &mut create => res,
        () = stop => create.await,
    };

    let error = result.expect_err("a server recovered by run tag has no create-time root evidence");
    assert!(
        matches!(
            error,
            crate::scaleway::ScalewayBackendError::AllocationOutcomeUnknown { .. }
        ),
        "{error:?}"
    );
    assert_eq!(control.stop_reason(), Some(StopReason::Interrupted));
    let request_lines = api.lock().requests.clone();
    let creates = request_lines
        .iter()
        .filter(|line| line.starts_with("POST ") && line.ends_with("/servers"))
        .count();
    assert_eq!(
        creates, 1,
        "the create must not be retried: {request_lines:?}"
    );
    assert!(
        request_lines
            .iter()
            .any(|line| line.starts_with("GET ") && line.contains("/servers")),
        "reconciliation must list by the production run tag: {request_lines:?}"
    );

    let server = api
        .lock()
        .servers
        .values()
        .next()
        .cloned()
        .expect("the reconciled server must remain recorded");
    assert!(
        server.tags.contains(&identity.run_tag().to_owned()),
        "the create request must carry the run tag: {:?}",
        server.tags
    );
    assert!(
        server.tags.contains(&identity.expiry_tag()),
        "the create request must carry the expiry tag: {:?}",
        server.tags
    );
    assert!(
        ledger.find(ResourceKind::Server, &server.id).is_some(),
        "the reconciled server must be recorded"
    );
    assert!(
        ledger.has_unproven_root(),
        "a server recovered by tag keeps its root unproven"
    );

    let cleanup = backend
        .cleanup(&ledger)
        .await
        .expect_err("an unproven root blocks server deletion");
    assert!(
        cleanup
            .causes
            .iter()
            .any(|cause| cause.contains("create-time root volume could not be proven")),
        "{cleanup:?}"
    );
    let after_cleanup = api.lock().requests.clone();
    assert!(
        !after_cleanup
            .iter()
            .any(|line| line.starts_with("DELETE ") && line.contains("/servers/")),
        "the retained server must not be deleted: {after_cleanup:?}"
    );
    assert_eq!(
        api.server_ids(),
        vec![server.id.clone()],
        "the unproven server must remain present"
    );
    Ok(())
}
