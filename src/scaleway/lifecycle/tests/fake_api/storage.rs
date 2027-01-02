//! Volume, IP, and Block Storage handlers for the fake provider.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::{
    Request,
    Response,
    state::{FakeIp, FakeServer, FakeState, FakeVolume, page_items},
};

/// Creates an Instances API volume.
pub(super) fn create_instance_volume(
    state: &mut FakeState,
    zone: &str,
    request: &Request,
) -> Response {
    let id = state.next_id("vol");
    let size = request
        .body
        .get("size")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    let volume = FakeVolume {
        id: id.clone(),
        zone: zone.to_owned(),
        volume_type: String::from("b_ssd"),
        size,
        attached_to: None,
        tags: Vec::new(),
        project: String::new(),
    };
    state.instance_volumes.insert(id, volume.clone());
    Response::json(
        201,
        &json!({ "volume": { "id": volume.id, "zone": volume.zone } }),
    )
}

/// Lists Instances API volumes for one page.
pub(super) fn list_instance_volumes(state: &FakeState, request: &Request) -> Response {
    list_volume_page(
        &state.instance_volumes,
        request,
        state.knobs.page_size,
        |volume| volume_json(volume, is_attached(volume, &state.servers)),
    )
}

/// Lists one page of `volumes`, projecting each row with `render`.
fn list_volume_page(
    volumes: &BTreeMap<String, FakeVolume>,
    request: &Request,
    page_size: usize,
    render: impl Fn(&FakeVolume) -> Value,
) -> Response {
    let page = request
        .query
        .get("page")
        .and_then(|page| page.parse::<usize>().ok())
        .unwrap_or(1);
    let rows = volumes.values().collect::<Vec<_>>();
    let selected = page_items(&rows, page, page_size);
    Response::json(
        200,
        &json!({
            "volumes": selected
                .into_iter()
                .map(|volume| render(volume))
                .collect::<Vec<_>>(),
        }),
    )
}

/// Replaces an Instances API volume's tags.
pub(super) fn patch_instance_volume(
    state: &mut FakeState,
    id: &str,
    request: &Request,
) -> Response {
    if state.knobs.fail_patch_instance_volume {
        return Response::error(503, "volume tag rejected");
    }
    if state.knobs.fail_root_tag && id.starts_with("vol-") {
        return Response::error(503, "root tag rejected");
    }
    if state.knobs.not_found_root_tag && id.starts_with("vol-") {
        return Response::error(404, "root tag target not found");
    }
    let tags = request_tags(request);
    let Some(volume) = state.instance_volumes.get_mut(id) else {
        return Response::error(404, "no such volume");
    };
    volume.tags = tags;
    let render = volume_json(volume, is_attached(volume, &state.servers));
    sync_server_volumes(state);
    Response::json(200, &json!({ "volume": render }))
}

/// Returns one Instances API volume.
pub(super) fn get_instance_volume(state: &FakeState, id: &str) -> Response {
    if state.knobs.hide_get_instance_volume {
        return Response::error(404, "no such volume");
    }
    if state.knobs.fail_get_instance_volume {
        return Response::error(500, "volume read failed");
    }
    state.instance_volumes.get(id).map_or_else(
        || Response::error(404, "no such volume"),
        |volume| {
            Response::json(
                200,
                &json!({ "volume": volume_json(volume, is_attached(volume, &state.servers)) }),
            )
        },
    )
}

/// Deletes one Instances API volume.
pub(super) fn delete_instance_volume(state: &mut FakeState, id: &str) -> Response {
    if state.knobs.deny_instance_volume_delete {
        return Response::error(403, "denied");
    }
    match state.instance_volumes.remove(id) {
        Some(_) => Response::empty(204),
        None => Response::error(404, "no such volume"),
    }
}

/// Lists IPs for one page.
pub(super) fn list_ips(state: &FakeState, request: &Request) -> Response {
    let page = request
        .query
        .get("page")
        .and_then(|page| page.parse::<usize>().ok())
        .unwrap_or(1);
    let ips = state.ips.values().collect::<Vec<_>>();
    let selected = page_items(&ips, page, state.knobs.page_size);
    Response::json(
        200,
        &json!({ "ips": selected.into_iter().map(|ip| ip_json(ip)).collect::<Vec<_>>() }),
    )
}

/// Returns one IP.
pub(super) fn get_ip(state: &FakeState, id: &str) -> Response {
    if state.knobs.hide_get_ip {
        return Response::error(404, "no such ip");
    }
    if state.knobs.fail_get_ip {
        return Response::error(500, "ip read failed");
    }
    state.ips.get(id).map_or_else(
        || Response::error(404, "no such ip"),
        |ip| Response::json(200, &json!({ "ip": ip_json(ip) })),
    )
}

/// Replaces a public IP's tags.
pub(super) fn patch_ip(state: &mut FakeState, id: &str, request: &Request) -> Response {
    if state.knobs.fail_patch_ip {
        return Response::error(503, "ip tag rejected");
    }
    let tags = request_tags(request);
    let Some(ip) = state.ips.get_mut(id) else {
        return Response::error(404, "no such ip");
    };
    ip.tags = tags;
    let render = ip_json(ip);
    sync_server_ips(state);
    Response::json(200, &json!({ "ip": render }))
}

/// Deletes one IP.
pub(super) fn delete_ip(state: &mut FakeState, id: &str) -> Response {
    if state.knobs.deny_ip_delete {
        return Response::error(403, "denied");
    }
    match state.ips.remove(id) {
        Some(_) => Response::empty(204),
        None => Response::error(404, "no such ip"),
    }
}

/// Lists Block Storage volumes for one page.
pub(super) fn list_block_volumes(state: &FakeState, request: &Request) -> Response {
    list_volume_page(
        &state.block_volumes,
        request,
        state.knobs.page_size,
        block_volume_json,
    )
}

/// Replaces a Block Storage volume's tags.
pub(super) fn patch_block_volume(state: &mut FakeState, id: &str, request: &Request) -> Response {
    if state.knobs.fail_patch_block_volume {
        return Response::error(503, "block volume tag rejected");
    }
    if state.knobs.fail_root_tag && id.starts_with("vol-") {
        return Response::error(503, "root tag rejected");
    }
    if state.knobs.not_found_root_tag && id.starts_with("vol-") {
        return Response::error(404, "root tag target not found");
    }
    let tags = request_tags(request);
    let Some(volume) = state.block_volumes.get_mut(id) else {
        return Response::error(404, "no such block volume");
    };
    volume.tags = tags;
    let render = block_volume_json(volume);
    sync_server_volumes(state);
    Response::json(200, &render)
}

/// Mirrors standalone volume PATCH results into attached server snapshots.
///
/// The fake renders a server's attachments from its own snapshot map, so a
/// volume tag PATCH must also update any server currently reporting that
/// volume rather than leaving a stale tag set on the server read path.
fn sync_server_volumes(state: &mut FakeState) {
    let tags_by_id: BTreeMap<String, Vec<String>> = state
        .instance_volumes
        .iter()
        .chain(state.block_volumes.iter())
        .map(|(id, volume)| (id.clone(), volume.tags.clone()))
        .collect();
    for server in state.servers.values_mut() {
        for attached in server.volumes.values_mut() {
            if let Some(tags) = tags_by_id.get(&attached.id) {
                attached.tags.clone_from(tags);
            }
        }
    }
}

/// Mirrors standalone IP PATCH results into attached server snapshots.
fn sync_server_ips(state: &mut FakeState) {
    let tags_by_id: BTreeMap<String, Vec<String>> = state
        .ips
        .iter()
        .map(|(id, ip)| (id.clone(), ip.tags.clone()))
        .collect();
    for server in state.servers.values_mut() {
        for attached in &mut server.ips {
            if let Some(tags) = tags_by_id.get(&attached.id) {
                attached.tags.clone_from(tags);
            }
        }
    }
}

/// Extracts the replacement tag list from a PATCH body.
fn request_tags(request: &Request) -> Vec<String> {
    request
        .body
        .get("tags")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |tags| {
            tags.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
}

/// Serializes one Block Storage volume.
fn block_volume_json(volume: &FakeVolume) -> Value {
    json!({
        "id": volume.id,
        "zone": volume.zone,
        "status": if volume.attached_to.is_some() { "in_use" } else { "available" },
        "size": volume.size,
        "project_id": if volume.project.is_empty() { Value::Null } else { Value::String(volume.project.clone()) },
        "tags": volume.tags,
    })
}

/// Returns one Block Storage volume.
pub(super) fn get_block_volume(state: &FakeState, id: &str) -> Response {
    if state.knobs.hide_block_get {
        return Response::error(404, "no such block volume");
    }
    if state.knobs.fail_get_block_volume {
        return Response::error(500, "block volume read failed");
    }
    state.block_volumes.get(id).map_or_else(
        || Response::error(404, "no such block volume"),
        |volume| Response::json(200, &block_volume_json(volume)),
    )
}

/// Deletes one Block Storage volume.
pub(super) fn delete_block_volume(state: &mut FakeState, id: &str) -> Response {
    if state.knobs.deny_block_volume_delete {
        return Response::error(403, "denied");
    }
    match state.block_volumes.remove(id) {
        Some(_) => Response::empty(204),
        None => Response::error(404, "no such block volume"),
    }
}

/// Serializes a server.
pub(super) fn server_json(server: &FakeServer) -> Value {
    let volumes = server
        .volumes
        .iter()
        .map(|(index, volume)| (index.clone(), volume_json(volume, true)))
        .collect::<Map<String, Value>>();
    json!({
        "id": server.id,
        "zone": server.zone,
        "project": server.project,
        "state": server.state,
        "tags": server.tags,
        "allowed_actions": ["poweron", "poweroff"],
        "public_ips": server.ips.iter().map(ip_json).collect::<Vec<_>>(),
        "volumes": volumes,
    })
}

/// Reports whether `volume` is attached to a server the fake still holds.
pub(super) fn is_attached(volume: &FakeVolume, servers: &BTreeMap<String, FakeServer>) -> bool {
    volume
        .attached_to
        .as_ref()
        .is_some_and(|id| servers.contains_key(id))
}

/// Serializes a volume, describing its attachment as `attached` says.
pub(super) fn volume_json(volume: &FakeVolume, attached: bool) -> Value {
    let server = volume
        .attached_to
        .as_ref()
        .filter(|_| attached)
        .map(|id| json!({ "id": id }));
    json!({
        "id": volume.id,
        "zone": volume.zone,
        // The provider reports an absent project as `null`, so the decoder
        // must read it as omitted rather than failing an attached volume.
        "project": if volume.project.is_empty() { Value::Null } else { Value::String(volume.project.clone()) },
        "volume_type": volume.volume_type,
        "size": volume.size,
        "state": if attached { "attached" } else { "available" },
        "server": server,
        "tags": volume.tags,
    })
}

/// Serializes an IP.
pub(super) fn ip_json(ip: &FakeIp) -> Value {
    json!({
        "id": ip.id,
        "address": ip.address,
        "dynamic": ip.dynamic,
        "tags": ip.tags,
        "project": if ip.project.is_empty() { Value::Null } else { Value::String(ip.project.clone()) },
        "zone": if ip.zone.is_empty() { Value::Null } else { Value::String(ip.zone.clone()) },
    })
}
