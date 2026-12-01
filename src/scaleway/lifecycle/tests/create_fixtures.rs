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
    Ok(Reply {
        status: 201,
        body: serde_json::to_string(&instance)?,
    })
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
pub(super) fn accepted() -> Reply {
    Reply {
        status: 204,
        body: String::new(),
    }
}

/// A successful attach response keeping the root and adding the cache.
pub(super) fn attached() -> Reply {
    Reply {
        status: 200,
        body: serde_json::json!({
            "server": {
                "id": "srv-1",
                "state": "stopped",
                "volumes": {
                    "0": {"id": "vol-root", "volume_type": "l_ssd"},
                    "1": {
                        "id": "11111111-1111-1111-1111-111111111111",
                        "volume_type": "sbs_volume"
                    }
                }
            }
        })
        .to_string(),
    }
}

/// The Block Storage status after attachment.
pub(super) fn cache_in_use() -> Reply {
    Reply {
        status: 200,
        body: include_str!("fixtures/block-volume-in-use.json").to_owned(),
    }
}

/// A successful lifecycle action response.
pub(super) fn action_accepted() -> Reply {
    Reply {
        status: 200,
        body: String::from("{}"),
    }
}

/// A successful power-on response.
pub(super) fn powered_on() -> Reply { action_accepted() }

/// A list reply reporting one server in `state`.
pub(super) fn instance_list(state: &str) -> Reply {
    Reply {
        status: 200,
        body: serde_json::json!({
            "servers": [{
                "id": "srv-1",
                "state": state,
            }]
        })
        .to_string(),
    }
}

/// A successful delete response.
pub(super) fn deleted() -> Reply {
    Reply {
        status: 204,
        body: String::new(),
    }
}

/// An empty instance listing, proving the rollback finished.
pub(super) fn empty_list() -> Reply {
    Reply {
        status: 200,
        body: String::from(r#"{"servers":[]}"#),
    }
}

/// A provider rejection of the user-data upload.
pub(super) fn rejected_upload() -> Reply {
    Reply {
        status: 400,
        body: String::from(r#"{"message":"invalid user data"}"#),
    }
}

/// A provider failure during the rollback delete.
pub(super) fn rejected_delete() -> Reply {
    Reply {
        status: 500,
        body: String::from(r#"{"message":"boom"}"#),
    }
}

/// A request carrying a cache volume and a cloud-init payload.
pub(super) fn request_with_user_data() -> InstanceRequest {
    request_builder()
        .volume_id(Some(String::from("11111111-1111-1111-1111-111111111111")))
        .cloud_init_user_data(Some(String::from(USER_DATA)))
        .build()
        .expect("a complete request should build")
}

/// The same request without a cloud-init payload.
pub(super) fn request_without_user_data() -> InstanceRequest {
    request_builder()
        .volume_id(Some(String::from("11111111-1111-1111-1111-111111111111")))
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
