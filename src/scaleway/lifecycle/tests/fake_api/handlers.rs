//! Server handlers for the fake provider.
//!
//! Each function answers one server route from [`super::FakeState`], applying
//! the requested mutation and returning the response the provider would send.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::{
    Request,
    Response,
    create::ensure_dynamic_ip,
    state::{FakeServer, FakeState, FakeVolume, PendingAttachment, page_items},
    storage::server_json,
};

/// Lists servers for one page.
pub(super) fn list_servers(state: &FakeState, _zone: &str, request: &Request) -> Response {
    let page = request
        .query
        .get("page")
        .and_then(|page| page.parse::<usize>().ok())
        .unwrap_or(1);
    let page_size = state.knobs.page_size;
    let servers = state.servers.values().collect::<Vec<_>>();
    let selected = page_items(&servers, page, page_size)
        .into_iter()
        .map(|server| {
            if state.knobs.wrong_list_id {
                let mut value = server_json(server);
                if let Some(object) = value.as_object_mut() {
                    object.insert(String::from("id"), json!(format!("{}-other", server.id)));
                }
                value
            } else {
                server_json(server)
            }
        })
        .collect::<Vec<_>>();
    Response::json(200, &json!({ "servers": selected }))
}

/// Returns one server.
pub(super) fn get_server(state: &FakeState, id: &str) -> Response {
    if state.knobs.hide_server_get {
        return Response::error(404, "no such server");
    }
    if state.knobs.fail_get_server {
        return Response::error(500, "server read failed");
    }
    state.servers.get(id).map_or_else(
        || Response::error(404, "no such server"),
        |server| Response::json(200, &json!({ "server": server_json(server) })),
    )
}

/// Deletes one server and releases its dynamic IPs.
pub(super) fn delete_server(state: &mut FakeState, id: &str) -> Response {
    if state.knobs.deny_server_delete {
        return Response::error(403, "denied");
    }
    if state.knobs.delete_requires_stopped
        && state
            .servers
            .get(id)
            .is_some_and(|server| server.state != "stopped")
    {
        return Response::error(409, "server must be stopped before deletion");
    }
    match state.servers.remove(id) {
        Some(server) => {
            if !state.knobs.dynamic_ip_survives_server_delete {
                for ip in server.ips.iter().filter(|ip| ip.dynamic) {
                    state.ips.remove(&ip.id);
                }
            }
            release_attachments(state, &server);
            Response::empty(204)
        }
        None => Response::error(404, "no such server"),
    }
}

/// Deletes every volume still attached to the deleted server.
///
/// The documented provider deletes attached volumes with their server, so a
/// server delete is data loss for any volume cleanup has not detached first.
/// Ignoring this would let a test pass a server delete that should have lost
/// the retained cache.
fn release_attachments(state: &mut FakeState, server: &FakeServer) {
    let keep_block = state.knobs.block_volume_survives_server_delete;
    for volume in server.volumes.values() {
        release_instance_volume(state, server, &volume.id);
        release_block_volume(state, server, &volume.id, keep_block);
    }
}

/// Removes an Instances volume attached to the deleted server.
fn release_instance_volume(state: &mut FakeState, server: &FakeServer, id: &str) {
    let attached = state
        .instance_volumes
        .get(id)
        .is_some_and(|held| held.attached_to.as_deref() == Some(server.id.as_str()));
    if attached {
        state.instance_volumes.remove(id);
    }
}

/// Releases a Block Storage volume attached to the deleted server, keeping it
/// detached when the survival knob models a volume the provider leaves behind.
fn release_block_volume(state: &mut FakeState, server: &FakeServer, id: &str, keep: bool) {
    let attached = state
        .block_volumes
        .get(id)
        .is_some_and(|held| held.attached_to.as_deref() == Some(server.id.as_str()));
    if !attached {
        return;
    }
    if keep {
        if let Some(held) = state.block_volumes.get_mut(id) {
            held.attached_to = None;
        }
    } else {
        state.block_volumes.remove(id);
    }
}

/// Applies a power action.
pub(super) fn server_action(state: &mut FakeState, id: &str, request: &Request) -> Response {
    let action = request
        .body
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let knobs = state.knobs.clone();
    if !state.servers.contains_key(id) {
        return Response::error(404, "no such server");
    }
    match action {
        "poweron" => {
            if knobs.fail_power_on {
                return Response::error(400, "poweron rejected");
            }
            let _ip = ensure_dynamic_ip(state, id);
            if let Some(server) = state.servers.get_mut(id) {
                server.state = String::from("running");
            }
        }
        "poweroff" => {
            if let Some(server) = state.servers.get_mut(id) {
                server.state = String::from("stopped");
            }
        }
        _ => return Response::error(400, "unknown action"),
    }
    Response::json(202, &json!({}))
}

/// Replaces the server's volume map.
///
/// Validation finishes before any attachment state changes, so a rejected
/// request leaves the provider untouched.
pub(super) fn patch_server(state: &mut FakeState, id: &str, request: &Request) -> Response {
    let replacement = match validated_replacement(state, id, request) {
        Ok(replacement) => replacement,
        Err(response) => return response,
    };
    if state.knobs.defer_volume_attach {
        state.pending_attachment = Some(PendingAttachment {
            server_id: id.to_owned(),
            volumes: replacement,
        });
        return Response::error(503, "attachment outcome unknown");
    }
    apply_replacement(state, id, replacement);
    Response::json(200, &json!({}))
}

/// Applies a previously deferred volume PATCH, as if the provider committed
/// the request after the client saw an ambiguous failure.
pub(super) fn commit_pending_attachment(state: &mut FakeState) {
    let Some(PendingAttachment { server_id, volumes }) = state.pending_attachment.take() else {
        return;
    };
    if state.servers.contains_key(&server_id) {
        apply_replacement(state, &server_id, volumes);
    }
}

/// Validates a volume-map update and builds the replacement map.
///
/// Every check runs before any state changes, so a rejected request leaves the
/// provider untouched.
fn validated_replacement(
    state: &FakeState,
    id: &str,
    request: &Request,
) -> Result<BTreeMap<String, FakeVolume>, Response> {
    if state.knobs.deny_volume_attach {
        return Err(Response::error(403, "denied"));
    }
    if state.knobs.reject_volume_attach {
        return Err(Response::error(400, "attachment rejected"));
    }
    let Some(volumes) = request.body.get("volumes").and_then(Value::as_object) else {
        return Err(Response::error(400, "volumes missing"));
    };
    if !state.servers.contains_key(id) {
        return Err(Response::error(404, "no such server"));
    }
    let mut replacement: BTreeMap<String, FakeVolume> = BTreeMap::new();
    for (index, entry) in volumes {
        let Some(volume_id) = entry.get("id").and_then(Value::as_str) else {
            return Err(Response::error(400, "volume id missing"));
        };
        // A server with an SBS root keeps that root in the Block Storage map,
        // and an SBS server's cache is a Block Storage volume too, so both
        // namespaces must be searched.
        let Some(volume) = state
            .instance_volumes
            .get(volume_id)
            .or_else(|| state.block_volumes.get(volume_id))
        else {
            return Err(Response::error(404, "no such volume"));
        };
        replacement.insert(index.clone(), volume.clone());
    }
    Ok(replacement)
}

/// Applies a validated replacement map to the server and its volumes.
fn apply_replacement(
    state: &mut FakeState,
    id: &str,
    mut replacement: BTreeMap<String, FakeVolume>,
) {
    let kept = replacement
        .values()
        .map(|volume| volume.id.clone())
        .collect::<Vec<_>>();
    // Clear the attachment only for volumes the replacement drops; a volume
    // still present keeps its server reference. The identifiers are collected
    // first so the server borrow ends before either volume map is mutated.
    let dropped = state.servers.get(id).map_or_else(Vec::new, |server| {
        server
            .volumes
            .values()
            .filter(|volume| !kept.contains(&volume.id))
            .map(|volume| volume.id.clone())
            .collect()
    });
    for volume_id in dropped {
        detach_volume(state, &volume_id);
    }
    for volume in replacement.values_mut() {
        volume.attached_to = Some(id.to_owned());
        attach_volume(state, volume);
    }
    if let Some(server) = state.servers.get_mut(id) {
        server.volumes = replacement;
    }
}

/// Clears the attachment recorded for `volume_id` in either API namespace.
///
/// An SBS root and an SBS server's cache live in the Block Storage map, while a
/// local root and its cache live in the Instances map.
fn detach_volume(state: &mut FakeState, volume_id: &str) {
    if let Some(volume) = state.instance_volumes.get_mut(volume_id) {
        volume.attached_to = None;
    }
    if let Some(volume) = state.block_volumes.get_mut(volume_id) {
        volume.attached_to = None;
    }
}

/// Stores `volume` in the API map that already owns its identifier.
///
/// The identifier's namespace decides where it belongs; inserting an SBS
/// volume into the Instances map would let a later lookup resolve it through
/// the wrong API.
fn attach_volume(state: &mut FakeState, volume: &FakeVolume) {
    if state.block_volumes.contains_key(&volume.id) {
        state
            .block_volumes
            .insert(volume.id.clone(), volume.clone());
    } else {
        state
            .instance_volumes
            .insert(volume.id.clone(), volume.clone());
    }
}
