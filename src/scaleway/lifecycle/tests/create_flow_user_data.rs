//! The combined SBS-response and user-data create path.
//!
//! #176 uploads configured cloud-init user-data through a separate PATCH after
//! creation and before the server is verified, attached or powered on. This
//! case combines that step with an SBS-rooted create response, which the
//! separate SBS and user-data tests do not exercise together.

use std::sync::Arc;

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    create_flow::{
        block_volume_reply,
        catalogue_reply,
        created_response,
        empty_image_page,
        image_page,
        power_on_reply,
        request,
        request_ledger,
    },
    http_stub::{Reply, request_url, with_stub},
};
use crate::{
    backend::Backend,
    bench::lifecycle::RecordingSink,
    boot_volume::BootVolumeType,
    scaleway::ScalewayBackend,
};

/// The cloud-init payload the case uploads.
const USER_DATA: &str = "#cloud-config\npackages: [jq]\n";

/// Scenario: an SBS-rooted create with configured user-data.
///
/// Invariant: the create body carries no user-data, the PATCH targets the new
/// server's user-data endpoint with the raw payload before the Block Storage
/// root read and power-on, and the returned handle carries the verified SBS
/// root.
#[rstest]
#[tokio::test]
async fn create_with_user_data_uploads_before_the_sbs_root_is_verified(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let mut request = request();
    request.cloud_init_user_data = Some(USER_DATA.to_owned());
    let replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        created_response(),
        Reply::new(204, String::new()),
        block_volume_reply(),
        power_on_reply(),
    ];

    let backend = backend_fixture.with_lifecycle_sink(sink.clone());
    let (result, requests) = with_stub(backend, replies, async |stubbed| {
        stubbed.create(&request, &request_ledger()).await
    })
    .await?;
    let handle = result?;
    assert_eq!(handle.id, "srv-sbs-recorded");
    let allocation = handle
        .boot_volume
        .context("the handle should carry the verified boot allocation")?;
    assert_eq!(allocation.root.id, "vol-sbs-root-recorded");
    assert_eq!(allocation.root.volume_type, BootVolumeType::Sbs);

    assert_eq!(requests.len(), 7);
    let upload = requests.get(4).context("user-data upload missing")?;
    assert!(
        upload.starts_with(
            "PATCH /instance/v1/zones/fr-par-2/servers/srv-sbs-recorded/user_data/cloud-init "
        ),
        "{upload}"
    );
    assert!(
        upload
            .to_ascii_lowercase()
            .contains("content-type: text/plain"),
        "{upload}"
    );
    assert!(upload.ends_with(USER_DATA), "{upload}");

    let block_read = requests.get(5).context("Block Storage read missing")?;
    assert_eq!(
        request_url(block_read)?.path(),
        "/block/v1/zones/fr-par-2/volumes/vol-sbs-root-recorded"
    );
    Ok(())
}
