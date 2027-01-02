//! Create, power, and delete handlers for the fake provider.
//!
//! The create handler honours the request's boot-volume template so the
//! production root verification and cache attachment see the same storage
//! type and capacity the caller asked for. It also allocates the dynamic
//! public address a real create returns, which cleanup must later release.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::{
    Request,
    Response,
    state::{FakeIp, FakeServer, FakeState, FakeVolume},
    storage::server_json,
};

/// Creates a stopped server with a root volume and optional dynamic address.
pub(super) fn create_server(state: &mut FakeState, zone: &str, request: &Request) -> Response {
    // A connection the fake closes without a response can be retried by the
    // client, so a repeat of the *same* allocation must not create a second
    // server; the retry reconciles against the server the first attempt made.
    if state.knobs.drop_create_response
        && allocation_tag(request).is_some_and(|tag| {
            state
                .servers
                .values()
                .any(|server| server.tags.iter().any(|existing| existing == tag))
        })
    {
        return Response::empty(0);
    }
    let id = state.next_id("srv");
    let (tags, project) = create_request_fields(request);
    let volumes = create_root_volume(state, zone, &id, request);
    let ips = initial_addresses(state, request);
    let server = FakeServer {
        id: id.clone(),
        zone: zone.to_owned(),
        project,
        state: String::from("stopped"),
        tags,
        volumes,
        ips,
    };
    state.servers.insert(id, server.clone());
    if state.knobs.drop_create_response {
        // The create is applied; the caller will see a closed connection.
        return Response::empty(0);
    }
    let response_server = if state.knobs.omit_root_from_response {
        let mut rendered = server.clone();
        rendered.volumes.clear();
        rendered
    } else {
        server
    };
    Response::json(201, &json!({ "server": server_json(&response_server) }))
}

/// Allocates the dynamic address a create request asks for.
///
/// The provider attaches the requested dynamic address at create time, so the
/// create response reports it before the server is ever powered on.
fn initial_addresses(state: &mut FakeState, request: &Request) -> Vec<FakeIp> {
    let wants_address = request
        .body
        .get("dynamic_ip_required")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !wants_address {
        return Vec::new();
    }
    let ip = allocate_dynamic_ip(state);
    vec![ip]
}

/// Allocates and records one dynamic public address.
pub(super) fn allocate_dynamic_ip(state: &mut FakeState) -> FakeIp {
    let ip = FakeIp {
        id: state.next_id("ip"),
        address: String::from("192.0.2.10"),
        dynamic: true,
        tags: Vec::new(),
        project: String::new(),
        zone: String::new(),
    };
    state.ips.insert(ip.id.clone(), ip.clone());
    ip
}

/// Returns the server's existing dynamic address, allocating one when absent.
///
/// A create already allocated the routed address, so power-on must reuse it
/// rather than allocate a second one the journal never recorded.
pub(super) fn ensure_dynamic_ip(state: &mut FakeState, id: &str) -> FakeIp {
    if let Some(existing) = state
        .servers
        .get(id)
        .and_then(|server| server.ips.iter().find(|ip| ip.dynamic).cloned())
    {
        return existing;
    }
    let ip = allocate_dynamic_ip(state);
    if let Some(server) = state.servers.get_mut(id) {
        server.ips.push(ip.clone());
    }
    ip
}

/// Creates the server's root volume from the request's boot template.
///
/// The request names the volume type and capacity; the fake honours both so a
/// production root check sees what the caller asked for. The scenario knobs
/// still override the type, omit the volume, or report a different capacity.
fn create_root_volume(
    state: &mut FakeState,
    zone: &str,
    server_id: &str,
    request: &Request,
) -> BTreeMap<String, FakeVolume> {
    if state.knobs.omit_root_volume {
        return BTreeMap::new();
    }
    let boot = request
        .body
        .get("volumes")
        .and_then(|volumes| volumes.get("0"));
    let requested_type = boot
        .and_then(|entry| entry.get("volume_type"))
        .and_then(Value::as_str);
    let volume_type = if state.knobs.sbs_root_volume {
        String::from("sbs_volume")
    } else {
        requested_type.unwrap_or("b_ssd").to_owned()
    };
    let is_sbs = volume_type == "sbs_volume";
    let requested_size = boot
        .and_then(|entry| entry.get("size"))
        .and_then(Value::as_u64);
    let size = root_size(state, requested_size);
    let root_id = state.next_id("vol");
    let root = FakeVolume {
        id: root_id.clone(),
        zone: zone.to_owned(),
        volume_type,
        size,
        attached_to: Some(server_id.to_owned()),
        tags: Vec::new(),
        project: String::new(),
    };
    if is_sbs {
        state.block_volumes.insert(root_id, root.clone());
    } else {
        state.instance_volumes.insert(root_id, root.clone());
    }
    BTreeMap::from([(String::from("0"), root)])
}

/// Returns the capacity the fake reports for the root volume.
///
/// The wrong-size knob reports a fixed 10 GB capacity, so a plan for any other
/// size must reject the substituted disk.
fn root_size(state: &FakeState, requested: Option<u64>) -> u64 {
    if state.knobs.wrong_root_size {
        return 10_000_000_000;
    }
    requested.unwrap_or(10_000_000_000)
}

/// Returns the tags and project named by a create request.
fn create_request_fields(request: &Request) -> (Vec<String>, String) {
    let tags = request
        .body
        .get("tags")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |tags| {
            tags.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        });
    let project = request
        .body
        .get("project")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    (tags, project)
}

/// Returns the allocation tag named by a create request, if any.
pub(super) fn allocation_tag(request: &Request) -> Option<&str> {
    request
        .body
        .get("tags")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(Value::as_str)
        .find(|tag| tag.starts_with(crate::ownership::ALLOCATION_TAG_PREFIX))
}
