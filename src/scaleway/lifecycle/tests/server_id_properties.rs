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
            zone: String::new(),
            project: String::new(),
            state: String::from("stopped"),
            allowed_actions: Vec::new(),
            image: None,
            commercial_type: None,
            public_ip: None,
            public_ips: Vec::new(),
            volumes: Some(volumes),
            from_create_response: false,
            unaccounted_addresses: Vec::new(),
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

/// A body with one usable identifier.
const SINGLE_ID_BODY: &str = r#"{"server":{"id":"srv-abc123","state":"stopped"}}"#;
/// The identifier in [`SINGLE_ID_BODY`].
const SINGLE_ID: &str = "srv-abc123";

/// A body with two `id` fields in one server object.
const DUPLICATE_ID_BODY: &str = r#"{"server":{"id":"srv-abc","id":"srv-def","state":"stopped"}}"#;
/// The first identifier in [`DUPLICATE_ID_BODY`].
const FIRST_ID: &str = "srv-abc";

/// A body with two `server` objects.
const DUPLICATE_SERVER_BODY: &str = r#"{"server":{"id":"srv-abc"},"server":{"id":"srv-def"}}"#;

proptest! {
    /// A truncation point before the identifier completes yields no ID, and
    /// one after it yields the complete value.
    #[test]
    fn truncation_returns_the_id_only_after_it_completes(cut in 0..=SINGLE_ID_BODY.len()) {
        let close = SINGLE_ID_BODY
            .find(SINGLE_ID)
            .expect("the id is present")
            + SINGLE_ID.len();
        let prefix = SINGLE_ID_BODY
        .as_bytes()
        .get(..cut)
        .expect("the generated cut is within the body");
    let result = created_server_id(prefix);
        if cut > close {
            prop_assert_eq!(result.as_deref(), Some(SINGLE_ID));
        } else {
            prop_assert_eq!(result, None);
        }
    }

    /// A prefix that includes the second `id` key is ambiguous, while one that
    /// stops before it still carries the first complete identifier.
    #[test]
    fn truncation_after_a_duplicate_id_key_yields_none(
        cut in 0..=DUPLICATE_ID_BODY.len(),
    ) {
        let first_close = DUPLICATE_ID_BODY
            .find(FIRST_ID)
            .expect("the first id is present")
            + FIRST_ID.len();
        let second_key_close = DUPLICATE_ID_BODY
            .rfind("\"id\"")
            .expect("the second key is present")
            + 3;
        let prefix = DUPLICATE_ID_BODY
        .as_bytes()
        .get(..cut)
        .expect("the generated cut is within the body");
    let result = created_server_id(prefix);
        if cut <= first_close {
            prop_assert_eq!(result, None);
        } else if cut <= second_key_close {
            prop_assert_eq!(result.as_deref(), Some(FIRST_ID));
        } else {
            prop_assert_eq!(result, None);
        }
    }

    /// A prefix that includes the second `server` key is ambiguous, while one
    /// that stops before it still carries the first complete identifier.
    #[test]
    fn truncation_after_a_duplicate_server_key_yields_none(
        cut in 0..=DUPLICATE_SERVER_BODY.len(),
    ) {
        let first_close = DUPLICATE_SERVER_BODY
            .find(FIRST_ID)
            .expect("the first id is present")
            + FIRST_ID.len();
        let second_key_close = DUPLICATE_SERVER_BODY
            .rfind("\"server\"")
            .expect("the second server key is present")
            + 7;
        let prefix = DUPLICATE_SERVER_BODY
        .as_bytes()
        .get(..cut)
        .expect("the generated cut is within the body");
    let result = created_server_id(prefix);
        if cut <= first_close {
            prop_assert_eq!(result, None);
        } else if cut <= second_key_close {
            prop_assert_eq!(result.as_deref(), Some(FIRST_ID));
        } else {
            prop_assert_eq!(result, None);
        }
    }
}
