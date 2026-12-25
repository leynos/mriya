//! Every lifecycle operation reaches the configured API bases.
//!
//! Each operation is scripted against a loopback stub whose bases carry a
//! trailing slash. A path that hard-codes the production host, omits the
//! token, or joins a base and suffix into `//` fails here instead of in a live
//! account.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    base_request,
    create_flow::{catalogue_reply, empty_image_page, image_page},
    http_stub::{Reply, request_url, with_stub_trailing_slash},
    instances::{created_instance, local_plan},
    root_volume::{block_volume_reply, sbs_plan, sbs_server},
    snapshot,
    volumes::local_root,
    volumes_detach::attached_instance,
};
use crate::{
    backend::InstanceHandle,
    boot_volume::ImageStorage,
    scaleway::{
        ScalewayBackend,
        ScalewayBackendError,
        types::{Action, Zone},
    },
    volume::VolumeRequest,
};

/// A lifecycle operation that changes provider state.
#[derive(Clone, Copy, Debug)]
enum WriteOperation {
    CreateServer,
    CreateVolume,
    AttachPatch,
    DetachPatch,
    InstanceDelete,
    PowerOn,
    UserDataUpload,
}

impl WriteOperation {
    /// The scripted replies the operation consumes in order.
    fn script(self) -> Vec<Reply> {
        match self {
            Self::CreateServer => vec![created_instance()],
            Self::CreateVolume => vec![Reply::new(
                201,
                String::from(r#"{"volume":{"id":"vol-1","zone":"zone"}}"#),
            )],
            Self::AttachPatch => vec![Reply::new(200, String::from("{}"))],
            Self::DetachPatch => {
                vec![attached_instance(), Reply::new(200, String::from("{}"))]
            }
            Self::InstanceDelete | Self::UserDataUpload => vec![Reply::new(204, String::new())],
            Self::PowerOn => vec![Reply::new(202, String::from("{}"))],
        }
    }

    /// The method and path each captured request must carry, in order.
    fn expected(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::CreateServer => &[("POST", "/instance/v1/zones/zone/servers")],
            Self::CreateVolume => &[("POST", "/instance/v1/zones/zone/volumes")],
            Self::AttachPatch => &[("PATCH", "/instance/v1/zones/zone/servers/id")],
            Self::DetachPatch => &[
                ("GET", "/instance/v1/zones/zone/servers/id"),
                ("PATCH", "/instance/v1/zones/zone/servers/id"),
            ],
            Self::InstanceDelete => &[("DELETE", "/instance/v1/zones/zone/servers/id")],
            Self::PowerOn => &[("POST", "/instance/v1/zones/zone/servers/id/action")],
            Self::UserDataUpload => &[(
                "PATCH",
                "/instance/v1/zones/zone/servers/id/user_data/cloud-init",
            )],
        }
    }

    /// Runs the operation against `backend` and discards its success value.
    async fn run(self, backend: &ScalewayBackend) -> Result<(), ScalewayBackendError> {
        match self {
            Self::CreateServer => backend
                .create_instance_stopped(&base_request(), "img-test", &local_plan())
                .await
                .map(drop),
            Self::CreateVolume => backend
                .create_volume(&VolumeRequest::new("cache", 10_000_000_000, "zone", "proj"))
                .await
                .map(drop),
            Self::AttachPatch => {
                backend
                    .attach_volume(&instance_handle(), "vol-cache", &local_root())
                    .await
            }
            Self::DetachPatch => backend.detach_volume(&instance_handle(), "vol-cache").await,
            Self::InstanceDelete => backend.delete_instance(&instance_handle()).await,
            Self::PowerOn => {
                let snapshot = snapshot("id", "stopped", [Action::from("poweron")], None);
                backend
                    .power_on_if_needed(&Zone::from("zone"), &snapshot)
                    .await
            }
            Self::UserDataUpload => {
                backend
                    .set_cloud_init_user_data(&instance_handle(), "#cloud-config\n")
                    .await
            }
        }
    }
}

/// A lifecycle operation that only reads provider state.
#[derive(Clone, Copy, Debug)]
enum ReadOperation {
    BlockRead,
    InstanceGet,
    InstanceList,
    ImagePage,
    ProductPage,
}

impl ReadOperation {
    /// The scripted replies the operation consumes in order.
    fn script(self) -> Vec<Reply> {
        match self {
            Self::BlockRead => vec![block_volume_reply()],
            Self::InstanceGet => vec![created_instance()],
            Self::InstanceList => vec![
                Reply::new(
                    200,
                    include_str!("fixtures/listed-instance.json").to_owned(),
                ),
                Reply::new(200, String::from(r#"{"servers":[]}"#)),
            ],
            Self::ImagePage => vec![image_page(), empty_image_page()],
            Self::ProductPage => vec![catalogue_reply()],
        }
    }

    /// The method and path each captured request must carry, in order.
    fn expected(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::BlockRead => &[("GET", "/block/v1/zones/zone/volumes/vol-sbs-root-recorded")],
            Self::InstanceGet => &[("GET", "/instance/v1/zones/zone/servers/id")],
            Self::InstanceList => &[
                ("GET", "/instance/v1/zones/zone/servers"),
                ("GET", "/instance/v1/zones/zone/servers"),
            ],
            Self::ImagePage => &[
                ("GET", "/instance/v1/zones/zone/images"),
                ("GET", "/instance/v1/zones/zone/images"),
            ],
            Self::ProductPage => &[("GET", "/instance/v1/zones/zone/products/servers")],
        }
    }

    /// Runs the operation against `backend` and discards its success value.
    async fn run(self, backend: &ScalewayBackend) -> Result<(), ScalewayBackendError> {
        match self {
            Self::BlockRead => {
                let server = sbs_server().expect("the SBS fixture should decode");
                backend
                    .verify_root_volume(&server, "zone", &sbs_plan())
                    .await
                    .map(drop)
            }
            Self::InstanceGet => backend.get_instance(&instance_handle()).await.map(drop),
            Self::InstanceList => backend.list_instance(&instance_handle()).await.map(drop),
            Self::ImagePage => backend
                .resolve_image_id(&base_request(), ImageStorage::new(true, true))
                .await
                .map(drop),
            Self::ProductPage => backend.fetch_server_type("zone", "DEV1-S").await.map(drop),
        }
    }
}

/// The stable instance handle shared by the path cases.
fn instance_handle() -> InstanceHandle {
    InstanceHandle {
        id: String::from("id"),
        zone: String::from("zone"),
        boot_volume: None,
    }
}

/// Verifies every captured request uses the expected method, path and token.
fn assert_requests(requests: &[String], expected: &[(&str, &str)], label: &str) -> Result<()> {
    anyhow::ensure!(
        requests.len() == expected.len(),
        "{label}: expected {} request(s), got {}: {requests:?}",
        expected.len(),
        requests.len()
    );
    for (request, (method, path)) in requests.iter().zip(expected) {
        anyhow::ensure!(
            request.starts_with(&format!("{method} ")),
            "{label}: expected {method}: {request}"
        );
        anyhow::ensure!(
            request_url(request)?.path() == *path,
            "{label}: expected path {path}: {request}"
        );
        anyhow::ensure!(
            request
                .to_ascii_lowercase()
                .contains("x-auth-token: dummy\r\n"),
            "{label}: missing token: {request}"
        );
    }
    Ok(())
}

/// Scenario: every write operation reaches the configured trailing-slash base
/// with one slash and the configured token.
///
/// Invariant: the captured method and path match the operation's contract, so
/// a path that bypasses `instance_url` or `block_url` fails locally.
#[rstest]
#[case::create_server(WriteOperation::CreateServer)]
#[case::create_volume(WriteOperation::CreateVolume)]
#[case::attach_patch(WriteOperation::AttachPatch)]
#[case::detach_patch(WriteOperation::DetachPatch)]
#[case::instance_delete(WriteOperation::InstanceDelete)]
#[case::power_on(WriteOperation::PowerOn)]
#[case::user_data_upload(WriteOperation::UserDataUpload)]
#[tokio::test]
async fn write_operations_use_the_configured_base_with_one_slash(
    backend_fixture: ScalewayBackend,
    #[case] operation: WriteOperation,
) -> Result<()> {
    let (result, requests) =
        with_stub_trailing_slash(backend_fixture, operation.script(), async |backend| {
            operation.run(backend).await
        })
        .await?;
    result.expect("the scripted operation should succeed");
    assert_requests(&requests, operation.expected(), &format!("{operation:?}"))
}

/// Scenario: every read operation reaches the configured trailing-slash base
/// with one slash and the configured token.
///
/// Invariant: the captured method and path match the operation's contract, so
/// a path that bypasses `instance_url` or `block_url` fails locally.
#[rstest]
#[case::block_read(ReadOperation::BlockRead)]
#[case::instance_get(ReadOperation::InstanceGet)]
#[case::instance_list(ReadOperation::InstanceList)]
#[case::image_page(ReadOperation::ImagePage)]
#[case::product_page(ReadOperation::ProductPage)]
#[tokio::test]
async fn read_operations_use_the_configured_base_with_one_slash(
    backend_fixture: ScalewayBackend,
    #[case] operation: ReadOperation,
) -> Result<()> {
    let (result, requests) =
        with_stub_trailing_slash(backend_fixture, operation.script(), async |backend| {
            operation.run(backend).await
        })
        .await?;
    result.expect("the scripted operation should succeed");
    assert_requests(&requests, operation.expected(), &format!("{operation:?}"))
}
