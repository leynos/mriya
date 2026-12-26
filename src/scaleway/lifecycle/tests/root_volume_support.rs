//! Fixtures and helpers for the root-volume capture and verification tests.

use anyhow::{Context, Result};

use super::http_stub::Reply;
use crate::{
    boot_volume::{BootVolumePlan, BootVolumeType, CompatibilityDefault},
    scaleway::lifecycle::create::CreatedServer,
};

/// A 20 GB local plan, matching `local_server`.
pub(super) fn local_plan() -> BootVolumePlan {
    BootVolumePlan::new(
        BootVolumeType::Local,
        20_000_000_000,
        CompatibilityDefault::default(),
    )
}

/// A 20 GB Block Storage plan, matching `sbs_server` plus its block read.
pub(super) fn sbs_plan() -> BootVolumePlan {
    BootVolumePlan::new(
        BootVolumeType::Sbs,
        20_000_000_000,
        CompatibilityDefault::default(),
    )
}

/// Builds a created-server response whose boot entry is described by `json`.
pub(super) fn server(body: serde_json::Value) -> Result<CreatedServer> {
    serde_json::from_value(body).context("created-server fixture should decode")
}

/// A server whose root volume is a 20 GB local disk.
pub(super) fn local_server() -> Result<CreatedServer> {
    server(serde_json::json!({
        "id": "srv-1",
        "state": "stopped",
        "volumes": {
            "0": {
                "id": "vol-root",
                "size": 20_000_000_000u64,
                "volume_type": "l_ssd",
                "boot": true,
            }
        }
    }))
}

/// A server whose root volume is a Block Storage disk.
///
/// The recorded fixture omits the root volume's `name` and reports
/// `"size": null` on purpose: those are the provider shapes that broke SBS
/// parsing, and a null size is why the Block Storage read exists. Keeping the
/// response wrapper lets the same file serve the stubbed create tests that
/// post it as a raw body; the synthetic `create-server-sbs.json` remains the
/// minimal fixture those tests use.
pub(super) fn sbs_server() -> Result<CreatedServer> {
    #[derive(serde::Deserialize)]
    struct Wrapper {
        server: CreatedServer,
    }
    let wrapped: Wrapper =
        serde_json::from_str(include_str!("fixtures/create-server-sbs-recorded.json"))
            .context("recorded SBS create fixture should decode")?;
    Ok(wrapped.server)
}

/// A Block Storage read reporting the recorded fixture's 20 GB volume.
pub(super) fn block_volume_reply() -> Reply {
    Reply::new(
        200,
        String::from(r#"{"id":"vol-sbs-root-recorded","type":"sbs_5k","size":20000000000}"#),
    )
}

/// A server whose root entry reports no `volume_type`.
pub(super) fn untyped_server(size: Option<u64>) -> Result<CreatedServer> {
    let volume = size.map_or_else(
        || {
            serde_json::json!({
                "id": "vol-untyped",
                "boot": true,
            })
        },
        |bytes| {
            serde_json::json!({
                "id": "vol-untyped",
                "boot": true,
                "size": bytes,
            })
        },
    );
    server(serde_json::json!({
        "id": "srv-1",
        "state": "stopped",
        "volumes": {"0": volume}
    }))
}

/// A Block Storage read for the untyped fixture's volume.
pub(super) fn untyped_block_reply() -> Reply {
    Reply::new(
        200,
        String::from(r#"{"id":"vol-untyped","type":"sbs_5k","size":20000000000}"#),
    )
}
