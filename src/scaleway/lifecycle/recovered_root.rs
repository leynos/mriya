//! Root discovery for a create response that could not be read.
//!
//! When a 2xx create body is truncated, or its attachment map is malformed,
//! the body may still name the server while carrying no usable root volume.
//! Deleting that server would lose the only route to its root if the provider
//! keeps the volume after the server is removed. This module re-reads the
//! server's attachment map through the teardown endpoint before any rollback
//! and returns the root classification the caller must record.

use std::collections::HashMap;

use crate::{
    ownership::{AllocationScope, ResourceRef},
    scaleway::{
        lifecycle::{
            CreatedServer,
            models::VolumeModel,
            records::{CreatedRoot, created_root},
        },
        ports::ProviderReads,
    },
};

/// Returns whether `server` needs a teardown read to discover its root.
///
/// A parsed create response with no root entry and no attachment map at all,
/// or with a non-empty map whose root slot is missing or malformed, cannot
/// prove what the root volume is. An explicitly empty map is the provider
/// reporting no attachments and needs no second read.
fn needs_root_discovery(server: &CreatedServer) -> bool {
    server.reported_root_volume().is_none()
        && server
            .volumes
            .as_ref()
            .is_none_or(|volumes| !volumes.is_empty())
}

/// Classifies the root of a recovered create response, re-reading the server
/// when the create body carried no usable root evidence.
///
/// A readable create response's root is classified directly, unchanged. When
/// the map is missing or malformed, the server is read through the
/// identity- and scope-checked teardown endpoint, and the reported attachment
/// map is treated as the server's current root evidence. A read failure or an
/// omitted map is an error, so the caller leaves the server route in place
/// instead of deleting it.
pub(in crate::scaleway) async fn recover_root<R: ProviderReads>(
    reads: &R,
    scope: &AllocationScope,
    server: &CreatedServer,
) -> Result<CreatedRoot, String> {
    if !needs_root_discovery(server) {
        return Ok(created_root(reads, scope, server).await);
    }
    let resource = ResourceRef::server(&server.id, &scope.zone);
    let (observed, volumes) = reads
        .get_server_for_teardown(&resource, &scope.project_id)
        .await
        .map_err(|error| error.to_string())?;
    let discovered = discovered_server(server, observed, volumes);
    Ok(created_root(reads, scope, &discovered).await)
}

/// Builds the create-response shape from a teardown read's attachment map.
///
/// The recovered server keeps the create body's identifier and carries the
/// teardown read's attachment map as raw volume entries. `from_create_response`
/// stays set because the read was made to replace the unreadable create
/// response with the server's actual root.
fn discovered_server(
    original: &CreatedServer,
    observed: super::models::ServerModel,
    volumes: HashMap<String, VolumeModel>,
) -> CreatedServer {
    let raw_volumes = volumes
        .into_iter()
        .map(|(index, volume)| {
            let raw = serde_json::json!({
                "id": volume.id,
                "volume_type": volume.volume_type,
                "zone": volume.zone,
                "boot": index == "0",
            });
            (index, raw)
        })
        .collect();
    CreatedServer {
        id: original.id.clone(),
        zone: observed.zone,
        project: observed.project,
        state: observed.state,
        allowed_actions: observed.allowed_actions,
        public_ip: None,
        volumes: Some(raw_volumes),
        from_create_response: true,
    }
}
