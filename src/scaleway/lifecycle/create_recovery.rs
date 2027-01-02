//! Recovery of a partially readable create response.
//!
//! The full create model rejects a body when one field has an unexpected type,
//! but a body that is valid JSON may still carry the server identifier, its
//! attachment map, and usable public-address entries. Recovery handles each
//! public-address entry on its own so one malformed entry cannot discard a
//! sibling allocation the journal needs to release later. An entry that yields
//! a usable identifier is recorded; one that does not marks the allocation
//! unresolved instead.
//!
//! Recovery is pure so every body shape can be exercised without a provider.

use serde_json::{Map, Value};

use super::create_models::{CreatedPublicIp, CreatedServer};
use crate::ownership::UnaccountedPublicAddress;

/// Recovers as much of an unreadable server as the body still exposes.
///
/// The full model failed to decode, but a body that is valid JSON may still
/// carry a public address, a public-address list, and a volume map whose
/// entries the recording path understands. A truncated body yields only the
/// identifier: there is nothing else this client can honestly claim the
/// provider reported.
///
/// Public-address entries are recovered individually. An entry whose fields
/// fail to decode but whose `id` is a usable string still contributes that
/// identifier, so cleanup can release an address that survives server
/// deletion. An entry with no usable identifier is recorded as one
/// unidentified entry in [`CreatedServer::unaccounted_addresses`], because it
/// may name an allocation whose release cannot be tracked.
///
/// For example, a body carrying one valid address entry and a sibling entry
/// with a malformed `dynamic` field yields both identifiers, while two
/// malformed entries with no identifier record two unidentified entries.
pub(in crate::scaleway) fn recovered_server(body: &[u8], id: &str) -> CreatedServer {
    let fallback = fallback_server(id);
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return fallback;
    };
    let Some(server) = value.get("server").and_then(Value::as_object) else {
        return fallback;
    };
    let addresses = recover_addresses(server);
    CreatedServer {
        id: id.to_owned(),
        zone: String::new(),
        project: String::new(),
        state: server
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        allowed_actions: Vec::new(),
        image: server
            .get("image")
            .and_then(|raw| serde_json::from_value(raw.clone()).ok()),
        commercial_type: server
            .get("commercial_type")
            .and_then(Value::as_str)
            .map(str::to_owned),
        public_ip: addresses.single,
        public_ips: addresses.list,
        volumes: server
            .get("volumes")
            .and_then(|raw| serde_json::from_value(raw.clone()).ok()),
        from_create_response: true,
        unaccounted_addresses: addresses.unaccounted,
    }
}

/// Builds the identifier-only server used when the body exposes nothing else.
fn fallback_server(id: &str) -> CreatedServer {
    CreatedServer {
        id: id.to_owned(),
        zone: String::new(),
        project: String::new(),
        state: String::new(),
        allowed_actions: Vec::new(),
        image: None,
        commercial_type: None,
        public_ip: None,
        public_ips: Vec::new(),
        volumes: None,
        from_create_response: true,
        unaccounted_addresses: Vec::new(),
    }
}

/// Public addresses recovered from a create response's `server` object.
struct RecoveredAddresses {
    /// Legacy singular address, when one was readable.
    single: Option<CreatedPublicIp>,
    /// Public addresses recovered from the list field.
    list: Vec<CreatedPublicIp>,
    /// Reported entries that lacked a usable allocation identifier.
    unaccounted: Vec<UnaccountedPublicAddress>,
}

/// Recovers the singular and list public-address fields independently.
///
/// A missing or null field reports no address. A list field of another JSON
/// type is treated as unaccounted rather than empty, because it may hide
/// entries this client cannot release.
fn recover_addresses(server: &Map<String, Value>) -> RecoveredAddresses {
    let (single, single_unaccounted) = recover_single_address(server);
    let (list, mut list_unaccounted) = recover_address_list(server);
    if single_unaccounted {
        list_unaccounted.insert(0, UnaccountedPublicAddress::unidentified());
    }
    RecoveredAddresses {
        single,
        list,
        unaccounted: list_unaccounted,
    }
}

/// Recovers the legacy singular `public_ip` field.
///
/// Returns the recovered address and whether an address was reported but
/// could not be accounted for.
fn recover_single_address(server: &Map<String, Value>) -> (Option<CreatedPublicIp>, bool) {
    let Some(raw) = server.get("public_ip").filter(|raw| !raw.is_null()) else {
        return (None, false);
    };
    recover_entry(raw).map_or((None, true), |ip| (Some(ip), false))
}

/// Recovers the `public_ips` list field entry by entry.
///
/// Returns the recovered entries and whether the field contained anything the
/// client could not account for.
fn recover_address_list(
    server: &Map<String, Value>,
) -> (Vec<CreatedPublicIp>, Vec<UnaccountedPublicAddress>) {
    let Some(raw) = server.get("public_ips").filter(|raw| !raw.is_null()) else {
        return (Vec::new(), Vec::new());
    };
    let Some(entries) = raw.as_array() else {
        // A non-array field cannot establish how many addresses it reports,
        // so the count stays unknown until an operator confirms removal.
        return (Vec::new(), vec![UnaccountedPublicAddress::unknown_count()]);
    };
    let mut list = Vec::new();
    let mut unaccounted = Vec::new();
    for entry in entries {
        match recover_entry(entry) {
            Some(ip) => {
                if has_usable_id(&ip) && ip.dynamic.is_none() {
                    unaccounted.push(UnaccountedPublicAddress::identified(
                        ip.id.clone().unwrap_or_default(),
                    ));
                }
                list.push(ip);
            }
            None => unaccounted.push(UnaccountedPublicAddress::unidentified()),
        }
    }
    (list, unaccounted)
}

/// Recovers one public-address entry, requiring a usable identifier.
///
/// A well-formed entry decodes through serde. An entry with a malformed
/// optional field still contributes its identifier and any readable metadata,
/// because dropping it would leave cleanup without an allocation to release.
/// An entry whose identifier is absent, blank, or not a string returns `None`.
fn recover_entry(raw: &Value) -> Option<CreatedPublicIp> {
    if let Ok(ip) = serde_json::from_value::<CreatedPublicIp>(raw.clone()) {
        return has_usable_id(&ip).then_some(ip);
    }
    salvage_entry(raw)
}

/// Extracts an identifier and readable metadata from a malformed entry.
fn salvage_entry(raw: &Value) -> Option<CreatedPublicIp> {
    let object = raw.as_object()?;
    let id = object.get("id").and_then(Value::as_str)?;
    if id.trim().is_empty() {
        return None;
    }
    Some(CreatedPublicIp {
        id: Some(id.to_owned()),
        address: object
            .get("address")
            .and_then(Value::as_str)
            .map(str::to_owned),
        dynamic: object.get("dynamic").and_then(Value::as_bool),
    })
}

/// Reports whether a decoded address names an allocation cleanup can release.
fn has_usable_id(ip: &CreatedPublicIp) -> bool {
    ip.id.as_deref().is_some_and(|id| !id.trim().is_empty())
}
