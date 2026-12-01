//! Generated identifiers and bodies checked against the scanner's invariants.
//!
//! These are sampled properties over arbitrary strings and constructed JSON
//! bodies, complementing the named cases in `server_id.rs`.

use std::collections::HashMap;

use proptest::prelude::*;
use serde_json::{Value, json};

use super::super::{
    create::CreatedServer,
    server_id::{created_server_id, is_usable_server_id},
};

/// The reference rule for a usable identifier.
fn expected_usable(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

/// One value a generated `id` field can carry.
#[derive(Clone, Debug)]
enum IdField {
    /// A string value, which may or may not be usable.
    Text(String),
    /// A null value.
    Null,
    /// A number, which names no server.
    Number(i64),
}

/// Generates one `id` field value.
fn id_field() -> impl Strategy<Value = IdField> {
    prop_oneof![
        3 => any::<String>().prop_map(IdField::Text),
        1 => Just(IdField::Null),
        1 => any::<i64>().prop_map(IdField::Number),
    ]
}

/// Builds a create-response body with the given `server` objects and `id`
/// fields, preserving duplicate keys that `serde_json::Map` would collapse.
fn body_with(servers: &[Vec<IdField>]) -> String {
    let objects: Vec<String> = servers.iter().map(|fields| server_object(fields)).collect();
    format!("{{{}}}", objects.join(","))
}

/// Builds one `server` object with its repeated `id` fields and fixed state.
fn server_object(fields: &[IdField]) -> String {
    let mut members: Vec<String> = fields.iter().map(id_member).collect();
    members.push(String::from("\"state\":\"stopped\""));
    format!("\"server\":{{{}}}", members.join(","))
}

/// Builds one `id` member for a generated field value.
fn id_member(field: &IdField) -> String {
    let value = match field {
        IdField::Text(text) => serde_json::to_string(text).expect("a string should encode"),
        IdField::Null => String::from("null"),
        IdField::Number(number) => number.to_string(),
    };
    format!("\"id\":{value}")
}

proptest! {
    /// Arbitrary strings are usable exactly when they are one safe path
    /// segment.
    #[test]
    fn usability_matches_the_character_rule(id in ".*") {
        prop_assert_eq!(is_usable_server_id(&id), expected_usable(&id));
    }

    /// Recovery yields an identifier only for exactly one server object with
    /// exactly one usable string `id`.
    #[test]
    fn recovery_requires_one_usable_identifier(
        servers in prop::collection::vec(
            prop::collection::vec(id_field(), 0..3),
            0..3,
        ),
    ) {
        let body = body_with(&servers);
        let expected = match servers.as_slice() {
            [fields] => match fields.as_slice() {
                [IdField::Text(id)] if expected_usable(id) => Some(id.clone()),
                _ => None,
            },
            _ => None,
        };
        prop_assert_eq!(created_server_id(body.as_bytes()), expected);
    }

    /// A boot-flagged entry wins; otherwise index `"0"` is the fallback.
    #[test]
    fn boot_selection_prefers_the_flag_then_index_zero(
        indexes in prop::sample::subsequence(vec!["0", "1", "2", "3"], 0..=4),
        flags in prop::collection::vec(any::<bool>(), 0..=4),
    ) {
        let entries: Vec<(&str, bool)> = indexes
            .iter()
            .copied()
            .zip(flags.iter().copied())
            .collect();
        let volumes: HashMap<String, Value> = entries
            .iter()
            .map(|(index, boot)| {
                (
                    String::from(*index),
                    json!({"id": format!("vol-{index}"), "boot": boot}),
                )
            })
            .collect();
        let server = CreatedServer {
            id: String::from("srv-1"),
            state: String::from("stopped"),
            allowed_actions: Vec::new(),
            public_ip: None,
            volumes: Some(volumes),
        };

        let selected = server
            .boot_volume()
            .expect("the generated entries should decode");
        let has_boot = entries.iter().any(|(_, boot)| *boot);
        let has_zero = entries.iter().any(|(index, _)| *index == "0");
        if has_boot {
            let (index, volume) = selected.expect("a boot-flagged entry is selected");
            prop_assert!(volume.boot);
            prop_assert_eq!(volume.id, format!("vol-{index}"));
        } else if has_zero {
            let (index, volume) = selected.expect("index zero is the fallback");
            prop_assert_eq!(index, "0");
            prop_assert!(!volume.boot);
            prop_assert_eq!(volume.id, String::from("vol-0"));
        } else {
            prop_assert!(selected.is_none());
        }
    }
}
