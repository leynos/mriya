//! JSON fixtures matching the `scw` CLI's machine-readable output.

/// Renders `(id, zone, tags)` triples as comma-separated JSON objects.
///
/// Values are inserted without JSON escaping, so they must not contain
/// quotes, backslashes, or any JSON control character. A newline is the easy
/// one to miss: it needs no quote or backslash, yet inserting it unescaped
/// yields invalid JSON rather than the ID the script meant.
fn json_tagged_resources(items: &[(&str, &str, &[&str])]) -> String {
    items
        .iter()
        .map(|(id, zone, tags)| {
            let tags_json = tags
                .iter()
                .map(|tag| format!("\"{tag}\""))
                .collect::<Vec<_>>()
                .join(",");
            format!(
                "{{\"id\":\"{id}\",\"zone\":\"{zone}\",\"tags\":[{tags_json}],\"references\":[]}}"
            )
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Produces a minimal JSON payload matching `scw instance server list -o json`.
#[must_use]
pub fn json_servers(servers: &[(&str, &str, &[&str])]) -> String {
    let items = json_tagged_resources(servers);
    format!(
        "{{\"servers\":[{items}],\"total_count\":{}}}",
        servers.len()
    )
}

/// Produces a volume listing whose one volume is attached to `resource_id`.
///
/// The tuple is `(id, zone, optional tag, resource_id)`.
#[must_use]
fn json_volume_with_reference(volume: (&str, &str, Option<&str>, &str)) -> String {
    let (id, zone, tag, resource_id) = volume;
    let tags = tag.map_or_else(String::new, |value| format!("\"{value}\""));
    format!(
        concat!(
            "{{\"volumes\":[{{\"id\":\"{id}\",\"zone\":\"{zone}\",",
            "\"tags\":[{tags}],\"references\":[{{\"id\":\"ref-1\",",
            "\"product_resource_type\":\"instance_server\",",
            "\"product_resource_id\":\"{resource_id}\",",
            "\"status\":\"attached\"}}]}}],\"total_count\":1}}"
        ),
        id = id,
        zone = zone,
        tags = tags,
        resource_id = resource_id,
    )
}

/// Produces a volume listing whose one tagged volume is attached to
/// `resource_id`.
#[must_use]
pub fn json_volume_attached(id: &str, zone: &str, tag: &str, resource_id: &str) -> String {
    json_volume_with_reference((id, zone, Some(tag), resource_id))
}

/// Produces a listing whose one untagged volume is attached to `resource_id`.
///
/// The tuple is `(id, zone, resource_id)`.
#[must_use]
pub fn json_volume_attached_untagged(volume: (&str, &str, &str)) -> String {
    let (id, zone, resource_id) = volume;
    json_volume_with_reference((id, zone, None, resource_id))
}

/// Produces a listing whose one untagged volume has a reference with no ID.
///
/// The tuple is `(id, zone)`.
#[must_use]
pub fn json_volume_reference_without_id(volume: (&str, &str)) -> String {
    let (id, zone) = volume;
    format!(
        concat!(
            "{{\"volumes\":[{{\"id\":\"{id}\",\"zone\":\"{zone}\",",
            "\"tags\":[],\"references\":[{{\"id\":\"ref-1\",",
            "\"product_resource_type\":\"instance_server\",",
            "\"status\":\"attached\"}}]}}],\"total_count\":1}}"
        ),
        id = id,
        zone = zone,
    )
}

/// Produces a volume listing that omits the attachment state.
#[must_use]
pub fn json_volume_without_references(id: &str, zone: &str, tag: &str) -> String {
    format!(
        concat!(
            "{{\"volumes\":[{{\"id\":\"{id}\",\"zone\":\"{zone}\",",
            "\"tags\":[\"{tag}\"]}}],\"total_count\":1}}"
        ),
        id = id,
        zone = zone,
        tag = tag,
    )
}

/// Produces a minimal JSON payload matching `scw block volume list -o json`.
#[must_use]
pub fn json_volumes(volumes: &[(&str, &str, &[&str])]) -> String {
    let items = json_tagged_resources(volumes);
    format!(
        "{{\"volumes\":[{items}],\"total_count\":{}}}",
        volumes.len()
    )
}
