//! Withheld-response cases for every request path that must share the timeout.
//!
//! Each case points the backend at a loopback stub that reads the request but
//! sends no headers. Pausing Tokio time and advancing past `HTTP_TIMEOUT`
//! proves the request builder applied its deadline before any response could
//! arrive, without waiting thirty wall-clock seconds.

use std::time::Duration;

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    base_request,
    http_stub::{Reply, StubApi},
    instances::local_plan,
    resolved_boot,
    root_volume::{sbs_plan, sbs_server},
    test_ledger,
    volumes::local_root,
};
use crate::{
    backend::InstanceHandle,
    scaleway::{ScalewayBackend, ScalewayBackendError, lifecycle::HTTP_TIMEOUT},
    volume::VolumeRequest,
};

/// One production operation whose request must carry the shared deadline.
#[derive(Clone, Copy, Debug)]
enum WithheldOperation {
    CreateServer,
    CreateVolume,
    AttachPatch,
    BlockRead,
    UserDataUpload,
    InstanceList,
}

impl WithheldOperation {
    /// Runs the operation against `backend`.
    async fn run(self, backend: &ScalewayBackend) -> Result<(), ScalewayBackendError> {
        let handle = InstanceHandle {
            id: String::from("id"),
            zone: String::from("zone"),
            boot_volume: None,
            provisioned: None,
        };
        match self {
            Self::CreateServer => backend
                .create_instance_stopped(
                    &base_request(),
                    &resolved_boot("img-test", &local_plan()),
                    &test_ledger(),
                )
                .await
                .map(drop),
            Self::CreateVolume => backend
                .create_volume(
                    &VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"),
                    &test_ledger(),
                )
                .await
                .map(drop),
            Self::AttachPatch => {
                backend
                    .attach_volume(&handle, "vol-cache", &local_root())
                    .await
            }
            Self::BlockRead => {
                let server = sbs_server().expect("the SBS fixture should decode");
                backend
                    .verify_root_volume(&server, "zone", &sbs_plan())
                    .await
                    .map(drop)
            }
            Self::UserDataUpload => {
                backend
                    .set_cloud_init_user_data(&handle, "#cloud-config\n")
                    .await
            }
            Self::InstanceList => backend.list_instance(&handle).await.map(drop),
        }
    }
}

/// Scenario: a provider that never sends headers exceeds the shared timeout.
///
/// Invariant: every production call returns at its configured deadline once
/// the paused clock advances past `HTTP_TIMEOUT`. Read-style and whole-call
/// paths report a `Provider` error beginning `Request:`; a volume create is
/// ambiguous because the POST may have been accepted, so it reports
/// [`ScalewayBackendError::AllocationOutcomeUnknown`] naming the timeout
/// instead of treating it as a definite refusal.
#[rstest]
#[case::create_server(WithheldOperation::CreateServer)]
#[case::create_volume(WithheldOperation::CreateVolume)]
#[case::attach_patch(WithheldOperation::AttachPatch)]
#[case::block_read(WithheldOperation::BlockRead)]
#[case::user_data_upload(WithheldOperation::UserDataUpload)]
#[case::instance_list(WithheldOperation::InstanceList)]
#[tokio::test]
async fn a_withheld_response_times_out_through_the_shared_boundary(
    backend_fixture: ScalewayBackend,
    #[case] operation: WithheldOperation,
) -> Result<()> {
    let mut backend = backend_fixture;
    if matches!(operation, WithheldOperation::CreateVolume) {
        // An expired reconciliation window keeps the assertion on the request
        // deadline itself: no listing I/O starts after the withheld POST.
        backend.wait_timeout = Duration::ZERO;
    }
    let stub = StubApi::start(vec![Reply::withheld()]).await?;
    backend.instance_api_base.clone_from(&stub.base_url);
    backend.block_api_base.clone_from(&stub.block_base_url);

    let call_backend = backend.clone();
    let mut call = tokio::spawn(async move { operation.run(&call_backend).await });
    stub.wait_for_requests(1).await?;

    // Pause only after the stub has received the request, so loopback socket
    // work cannot let the clock auto-advance before the production deadline
    // is armed.
    tokio::time::pause();
    tokio::time::advance(HTTP_TIMEOUT + Duration::from_secs(1)).await;
    let completed = tokio::time::timeout(Duration::from_secs(2), &mut call)
        .await
        .context("the request should return at its configured deadline")?;
    let result = completed.context("the request task should not panic")?;
    let error = result.expect_err("an unanswered request must fail");
    if matches!(operation, WithheldOperation::CreateVolume) {
        assert!(
            matches!(
                &error,
                ScalewayBackendError::AllocationOutcomeUnknown { detail, .. }
                    if detail.contains("timed out")
            ),
            "expected an ambiguous timed-out volume create for {operation:?}: {error:?}"
        );
    } else {
        assert!(
            matches!(
                &error,
                ScalewayBackendError::Provider { message } if message.starts_with("Request:")
            ),
            "expected a request provider error for {operation:?}: {error:?}"
        );
    }
    stub.shutdown().await;
    Ok(())
}
