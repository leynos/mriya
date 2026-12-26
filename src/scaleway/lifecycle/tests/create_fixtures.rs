//! Shared fixtures for the create-workflow tests.
//!
//! The success and rollback suites script the same provider calls, so the
//! responses, the resolved boot plan, and the requests live here rather than
//! being duplicated in each module.

use anyhow::{Context, Result};

use super::http_stub::Reply;
use crate::{
    backend::InstanceRequest,
    boot_volume::{BootVolumePlan, BootVolumeType, CompatibilityDefault},
    scaleway::lifecycle::ResolvedBoot,
};

/// The size the plan and the derived create response agree on.
pub(super) const PLAN_BYTES: u64 = 20_000_000_000;

/// A cloud-config payload whose contents must reach the provider unchanged.
pub(super) const USER_DATA: &str = "#cloud-config\npackages:\n  - jq\n";

/// The already-resolved boot specification the workflow receives.
pub(super) fn resolved() -> ResolvedBoot {
    ResolvedBoot {
        plan: BootVolumePlan::new(
            BootVolumeType::Local,
            PLAN_BYTES,
            CompatibilityDefault::default(),
        ),
        image_id: String::from("img-test"),
    }
}

/// A create response derived from the shared detach fixture.
///
/// The fixture's root volume is stale (`b_ssd`), which this backend refuses,
/// so the root entry is replaced with the local disk the plan requests. The
/// state, and a stopped server permits `poweron` while a running one permits
/// `poweroff`.
pub(super) fn create_reply(state: &str) -> Result<Reply> {
    let allowed_actions: &[&str] = if state == "running" {
        &["poweroff"]
    } else {
        &["poweron"]
    };
    create_reply_with_actions(state, allowed_actions)
}

/// A create response whose server permits exactly `allowed_actions`.
pub(super) fn create_reply_with_actions(state: &str, allowed_actions: &[&str]) -> Result<Reply> {
    create_reply_with_public_ips(state, allowed_actions, None)
}

/// A create response that reports its public address only in `public_ips`.
pub(super) fn create_reply_with_public_ip_list(
    state: &str,
    allowed_actions: &[&str],
) -> Result<Reply> {
    create_reply_with_public_ips(
        state,
        allowed_actions,
        Some(serde_json::json!([
            {"id": "ip-list", "address": "192.0.2.10", "dynamic": true}
        ])),
    )
}

/// Builds a create reply, optionally replacing the legacy address with a list.
fn create_reply_with_public_ips(
    state: &str,
    allowed_actions: &[&str],
    public_ips: Option<serde_json::Value>,
) -> Result<Reply> {
    let mut instance: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/detach-instance.json"))
            .context("detach fixture is not JSON")?;
    let server = instance
        .pointer_mut("/server")
        .context("detach fixture has no server")?;
    replace_field(server, "/id", serde_json::json!("srv-1"))?;
    replace_field(server, "/state", serde_json::json!(state))?;
    replace_field(
        server,
        "/allowed_actions",
        serde_json::json!(allowed_actions),
    )?;
    replace_field(
        server,
        "/volumes",
        serde_json::json!({
            "0": {
                "id": "vol-root",
                "size": PLAN_BYTES,
                "volume_type": "l_ssd",
                "boot": true,
            }
        }),
    )?;
    if let Some(reported_ips) = public_ips {
        replace_field(server, "/public_ip", serde_json::Value::Null)?;
        replace_field(server, "/public_ips", reported_ips)?;
    }
    Ok(Reply::new(201, serde_json::to_string(&instance)?))
}

/// Replaces one field on the fixture's server object by JSON pointer.
fn replace_field(
    server: &mut serde_json::Value,
    path: &str,
    value: serde_json::Value,
) -> Result<()> {
    *server
        .pointer_mut(path)
        .context("detach fixture field is missing")? = value;
    Ok(())
}

/// The empty 2xx response the user-data endpoint documents.
pub(super) fn accepted() -> Reply { Reply::new(204, String::new()) }

/// A successful volume PATCH response.
pub(super) fn patched() -> Reply { Reply::new(200, String::from("{}")) }

/// A successful lifecycle action response.
pub(super) fn action_accepted() -> Reply { Reply::new(200, String::from("{}")) }

/// A successful power-on response.
pub(super) fn powered_on() -> Reply { action_accepted() }

/// A list reply reporting one server in `state`.
pub(super) fn instance_list(state: &str) -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "servers": [{
                "id": "srv-1",
                "state": state,
            }]
        })
        .to_string(),
    )
}

/// A successful delete response.
pub(super) fn deleted() -> Reply { Reply::new(204, String::new()) }

/// An empty instance listing, proving the rollback finished.
pub(super) fn empty_list() -> Reply { Reply::new(200, String::from(r#"{"servers":[]}"#)) }

/// A provider rejection of the user-data upload.
pub(super) fn rejected_upload() -> Reply {
    Reply::new(400, String::from(r#"{"message":"invalid user data"}"#))
}

/// A provider failure during the rollback delete.
pub(super) fn rejected_delete() -> Reply { Reply::new(500, String::from(r#"{"message":"boom"}"#)) }

/// A request carrying a cache volume and a cloud-init payload.
pub(super) fn request_with_user_data() -> InstanceRequest {
    request_builder()
        .volume_id(Some(String::from("vol-cache")))
        .cloud_init_user_data(Some(String::from(USER_DATA)))
        .build()
        .expect("a complete request should build")
}

/// The same request without a cloud-init payload.
pub(super) fn request_without_user_data() -> InstanceRequest {
    request_builder()
        .volume_id(Some(String::from("vol-cache")))
        .build()
        .expect("a complete request should build")
}

/// A complete request builder before the case-specific fields are set.
fn request_builder() -> crate::backend::InstanceRequestBuilder {
    InstanceRequest::builder()
        .image_label("image")
        .instance_type("type")
        .zone("zone")
        .project_id("proj")
        .architecture("x86_64")
}
