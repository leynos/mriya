//! Catalogue, image, and user-data routes for the fake provider.
//!
//! Production `Backend::create` reads the zone's instance-type catalogue and
//! image list before it posts a server, and uploads cloud-init user-data after
//! the server exists. These routes answer those reads and the upload so a test
//! can drive the whole create lifecycle against one stateful provider.

use serde_json::json;

use super::{Request, Response, state::FakeState};

/// Routes catalogue, image, and user-data requests.
pub(super) fn route(state: &mut FakeState, request: &Request) -> Response {
    let segments = request
        .path
        .trim_start_matches('/')
        .split('/')
        .collect::<Vec<_>>();
    match (request.method.as_str(), segments.as_slice()) {
        ("GET", ["instance", "v1", "zones", _zone, "products", "servers"]) => products(request),
        ("GET", ["instance", "v1", "zones", _zone, "images"]) => images(request),
        (
            "PATCH",
            [
                "instance",
                "v1",
                "zones",
                _zone,
                "servers",
                id,
                "user_data",
                _key,
            ],
        ) => user_data(state, id),
        _ => Response::error(404, "no route"),
    }
}

/// Returns one catalogue page listing the types the tests request.
fn products(request: &Request) -> Response {
    let page = request
        .query
        .get("page")
        .and_then(|page| page.parse::<u32>().ok())
        .unwrap_or(1);
    if page > 1 {
        return Response::json(200, &json!({ "servers": {} }));
    }
    let entry = json!({
        "volumes_constraint": {
            "min_size": 10_000_000_000_u64,
            "max_size": 100_000_000_000_u64,
        },
        "per_volume_constraint": {
            "l_ssd": {
                "min_size": 10_000_000_000_u64,
                "max_size": 100_000_000_000_u64,
            }
        },
        "arch": "x86_64",
        "capabilities": { "block_storage": true },
    });
    Response::json(
        200,
        &json!({ "servers": { "DEV1-S": entry.clone(), "type": entry } }),
    )
}

/// Returns one unified image on page 1 and an empty page after it.
fn images(request: &Request) -> Response {
    let page = request
        .query
        .get("page")
        .and_then(|page| page.parse::<u32>().ok())
        .unwrap_or(1);
    if page > 1 {
        return Response::json(200, &json!({ "images": [] }));
    }
    let arch = request.query.get("arch").map_or("x86_64", String::as_str);
    Response::json(
        200,
        &json!({
            "images": [{
                "id": "img-fake",
                "arch": arch,
                "state": "available",
                "creation_date": "2026-11-01T00:00:00Z",
                "root_volume": {
                    "size": 10_000_000_000_u64,
                    "volume_type": "unified",
                }
            }]
        }),
    )
}

/// Accepts or rejects the cloud-init user-data upload for one server.
fn user_data(state: &FakeState, id: &str) -> Response {
    if state.knobs.deny_user_data {
        return Response::error(400, "user-data rejected");
    }
    if state.servers.contains_key(id) {
        Response::empty(204)
    } else {
        Response::error(404, "no such server")
    }
}
