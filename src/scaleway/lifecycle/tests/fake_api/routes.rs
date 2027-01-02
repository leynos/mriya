//! Request routing for the stateful Scaleway API fake.

use std::sync::{Arc, Mutex, PoisonError};

use super::{
    FakeState,
    RecordedRequest,
    Request,
    Response,
    TagUpdate,
    catalogue,
    create::create_server,
    handlers::{delete_server, get_server, list_servers, patch_server, server_action},
    storage::{
        create_instance_volume,
        delete_block_volume,
        delete_instance_volume,
        delete_ip,
        get_block_volume,
        get_instance_volume,
        get_ip,
        list_block_volumes,
        list_instance_volumes,
        list_ips,
        patch_block_volume,
        patch_instance_volume,
        patch_ip,
    },
};

/// Records one request and any tag update it carries.
fn record_request(locked: &mut FakeState, request: &Request) {
    locked.record(&request.method, &request.path);
    locked.recorded_bodies.push(RecordedRequest {
        method: request.method.clone(),
        path: request.path.clone(),
        body: request.body.clone(),
    });
    if request.method != "PATCH" {
        return;
    }
    let Some(tags) = request
        .body
        .get("tags")
        .and_then(serde_json::Value::as_array)
    else {
        return;
    };
    let collected = tags
        .iter()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_owned)
        .collect();
    locked.tag_updates.push(TagUpdate {
        method: request.method.clone(),
        path: request.path.clone(),
        tags: collected,
    });
}

/// Routes one request against the fake state.
pub(super) fn route(state: &Arc<Mutex<FakeState>>, request: &Request) -> Response {
    let mut locked = state.lock().unwrap_or_else(PoisonError::into_inner);
    record_request(&mut locked, request);
    let segments = request
        .path
        .trim_start_matches('/')
        .split('/')
        .collect::<Vec<_>>();
    match (request.method.as_str(), segments.as_slice()) {
        ("POST", ["instance", "v1", "zones", zone, "servers"]) => {
            create_server(&mut locked, zone, request)
        }
        ("GET", ["instance", "v1", "zones", zone, "servers"]) => {
            list_servers(&locked, zone, request)
        }
        ("GET", ["instance", "v1", "zones", _zone, "servers", id]) => get_server(&locked, id),
        ("DELETE", ["instance", "v1", "zones", _zone, "servers", id]) => {
            delete_server(&mut locked, id)
        }
        ("POST", ["instance", "v1", "zones", _zone, "servers", id, "action"]) => {
            server_action(&mut locked, id, request)
        }
        ("PATCH", ["instance", "v1", "zones", _zone, "servers", id]) => {
            patch_server(&mut locked, id, request)
        }
        ("POST", ["instance", "v1", "zones", zone, "volumes"]) => {
            create_instance_volume(&mut locked, zone, request)
        }
        ("GET", ["instance", "v1", "zones", _zone, "volumes"]) => {
            list_instance_volumes(&locked, request)
        }
        ("GET", ["instance", "v1", "zones", _zone, "volumes", id]) => {
            get_instance_volume(&locked, id)
        }
        ("PATCH", ["instance", "v1", "zones", _zone, "volumes", id]) => {
            patch_instance_volume(&mut locked, id, request)
        }
        ("DELETE", ["instance", "v1", "zones", _zone, "volumes", id]) => {
            delete_instance_volume(&mut locked, id)
        }
        ("GET", ["instance", "v1", "zones", _zone, "ips"]) => list_ips(&locked, request),
        ("GET", ["instance", "v1", "zones", _zone, "ips", id]) => get_ip(&locked, id),
        ("PATCH", ["instance", "v1", "zones", _zone, "ips", id]) => {
            patch_ip(&mut locked, id, request)
        }
        ("DELETE", ["instance", "v1", "zones", _zone, "ips", id]) => delete_ip(&mut locked, id),
        ("GET", ["block", "v1", "zones", _zone, "volumes"]) => list_block_volumes(&locked, request),
        ("GET", ["block", "v1", "zones", _zone, "volumes", id]) => get_block_volume(&locked, id),
        ("PATCH", ["block", "v1", "zones", _zone, "volumes", id]) => {
            patch_block_volume(&mut locked, id, request)
        }
        ("DELETE", ["block", "v1", "zones", _zone, "volumes", id]) => {
            delete_block_volume(&mut locked, id)
        }
        _ => catalogue::route(&mut locked, request),
    }
}
