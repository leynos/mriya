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

/// A stop recorded while the create response is lost adopts the tagged server
/// once and leaves teardown able to remove every owned resource.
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

    let handle = result.expect("the reconciled server must be adopted for teardown");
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

    let server_tags = api
        .lock()
        .servers
        .get(&handle.id)
        .map_or_else(Vec::new, |server| server.tags.clone());
    assert!(
        server_tags.contains(&identity.run_tag().to_owned()),
        "the create request must carry the run tag: {server_tags:?}"
    );
    assert!(
        server_tags.contains(&identity.expiry_tag()),
        "the create request must carry the expiry tag: {server_tags:?}"
    );

    let report = backend
        .cleanup(&ledger)
        .await
        .expect("cleanup removes the reconciled server and its owned resources");
    assert!(
        report
            .removed
            .iter()
            .any(|resource| resource.kind() == ResourceKind::Server),
        "{report:?}"
    );
    assert!(api.server_ids().is_empty(), "the server must be gone");
    assert!(
        api.block_volume_ids().is_empty(),
        "the surviving SBS root must be removed"
    );
    assert!(
        api.ip_ids().is_empty(),
        "the surviving dynamic address must be released"
    );
    Ok(())
}
