//! JSON payload helpers for scripted provider tests.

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
            format!("{{\"id\":\"{id}\",\"zone\":\"{zone}\",\"tags\":[{tags_json}]}}")
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Produces a minimal JSON payload matching `scw instance server list -o json`.
///
/// # Parameters
///
/// - `servers`: triples of `(id, zone, tags)`, where `id` and `zone` are inserted without JSON
///   escaping and `tags` are rendered as a JSON string array. Quotes, backslashes, or JSON control
///   characters in any value produce invalid JSON.
///
/// # Returns
///
/// A JSON object with `servers` and `total_count` fields.
#[must_use]
pub fn json_servers(servers: &[(&str, &str, &[&str])]) -> String {
    let items = json_tagged_resources(servers);
    format!(
        "{{\"servers\":[{items}],\"total_count\":{}}}",
        servers.len()
    )
}

/// Produces a minimal JSON payload matching `scw block volume list -o json`.
///
/// # Parameters
///
/// - `volumes`: triples of `(id, zone, tags)`, where `id` and `zone` are inserted without JSON
///   escaping and `tags` are rendered as a JSON string array. Quotes, backslashes, or JSON control
///   characters in any value produce invalid JSON.
///
/// # Returns
///
/// A JSON object with `volumes` and `total_count` fields.
#[must_use]
pub fn json_volumes(volumes: &[(&str, &str, &[&str])]) -> String {
    let items = json_tagged_resources(volumes);
    format!(
        "{{\"volumes\":[{items}],\"total_count\":{}}}",
        volumes.len()
    )
}
