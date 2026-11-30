//! Recovering a server identifier from an undecodable create response.
//!
//! A truncated body is the case that matters: the identifier usually arrives
//! before the volumes, so re-parsing the whole document as JSON would lose an
//! identifier that is already present. The scan streams the document and takes
//! `server.id` as soon as it is complete, stopping before the truncated
//! remainder.

use std::cell::Cell;

use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, Visitor};

/// Reads `server.id` from a create response body, even when the rest of it is
/// not decodable.
///
/// Trailing bytes are ignored, which is safe because only a prefix of the
/// document has been understood at that point.
///
/// A blank, padded or otherwise unsafe identifier is reported as absent,
/// because a cleanup delete aimed at it could address a different server. The
/// identifier is never trimmed: only the exact value the provider sent can
/// name the same server again.
///
/// For example, a body carrying every expected field except one yields the
/// identifier, a body truncated after the identifier still yields it, and a
/// body that is not JSON at all yields `None`.
pub(in crate::scaleway) fn created_server_id(body: &[u8]) -> Option<String> {
    let found = Cell::new(IdRecord::default());
    let mut deserializer = serde_json::Deserializer::from_slice(body);
    // A parse failure before `server.id` completes leaves the record untouched;
    // any failure after it cannot erase a value already recorded.
    let scan = ServerIdSeed { found: &found }.deserialize(&mut deserializer);
    drop(scan);
    found.into_inner().unique()
}

/// Returns whether `id` can be used verbatim as one DELETE path segment.
///
/// A provider identifier is a UUID, so ASCII alphanumerics, `-` and `_` cover
/// every value that can safely name one server. Surrounding whitespace,
/// internal whitespace, path separators and any other character are refused
/// rather than trimmed or encoded: changing the identifier could make the
/// DELETE target a different server.
pub(in crate::scaleway) fn is_usable_server_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

/// What the scan has seen of the create response's server identity.
///
/// A response carrying two `server` objects, or more than one `server.id`
/// field, does not establish which server it allocated, so a delete aimed at
/// any value could destroy an unrelated one. The record therefore counts both
/// and lets a caller decide only when the response names exactly one server
/// through exactly one identifier field.
#[derive(Default)]
struct IdRecord {
    /// How many `server` objects the response carried.
    servers: usize,
    /// How many `id` fields the response's server object carried.
    id_fields: usize,
    /// Distinct non-blank identifiers, in arrival order.
    seen: Vec<String>,
}

impl IdRecord {
    /// Records that one more `server` object was read.
    const fn observe_server(&mut self) { self.servers += 1; }

    /// Records that one more `id` field was seen, whatever its value.
    const fn observe_id_field(&mut self) { self.id_fields += 1; }

    /// Records a usable string identifier, ignoring repeats.
    fn observe_id_value(&mut self, id: &str) {
        if !is_usable_server_id(id) || self.seen.iter().any(|known| known == id) {
            return;
        }
        self.seen.push(id.to_owned());
    }

    /// Returns the identifier only when the response named one server through
    /// one identifier field, and that field held one non-blank string.
    fn unique(self) -> Option<String> {
        match (self.servers, self.id_fields, self.seen.as_slice()) {
            (1, 1, [only]) => Some(only.clone()),
            _ => None,
        }
    }
}

/// Streams a create response until `server.id` has been read.
struct ServerIdSeed<'a> {
    /// Receives the identifiers. A `Cell` because serde's visitor takes `&self`.
    found: &'a Cell<IdRecord>,
}

impl<'de> DeserializeSeed<'de> for ServerIdSeed<'_> {
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for ServerIdSeed<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a create response object")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        while let Some(key) = map.next_key::<String>()? {
            if key != "server" {
                map.next_value::<IgnoredAny>()?;
                continue;
            }
            // The inner seed records the identifier itself, so a parse that
            // fails after it cannot discard what was already read.
            let mut record = self.found.take();
            record.observe_server();
            self.found.set(record);
            map.next_value_seed(ServerInnerSeed { found: self.found })?;
        }
        Ok(())
    }
}

/// Reads a `server` object, recording a string `id` as soon as it appears.
struct ServerInnerSeed<'a> {
    /// Receives each identifier the moment it completes.
    found: &'a Cell<IdRecord>,
}

impl<'de> DeserializeSeed<'de> for ServerInnerSeed<'_> {
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for ServerInnerSeed<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a server object")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        // The identifier is recorded the moment it arrives, so a body that is
        // truncated after it still yields the value even though the remaining
        // parse fails. Returning early would leave the map in an unadvanced
        // state, which the deserializer reports as an error.
        while let Some(key) = map.next_key::<String>()? {
            if key != "id" {
                map.next_value::<IgnoredAny>()?;
                continue;
            }
            // Count the field before reading it: a duplicate whose value is
            // null, blank, or truncated still makes the identity ambiguous.
            let mut record = self.found.take();
            record.observe_id_field();
            self.found.set(record);
            let value = map.next_value::<serde_json::Value>();
            self.record(value);
        }
        Ok(())
    }
}

impl ServerInnerSeed<'_> {
    /// Records `id` when it is a string, ignoring any other JSON value: a
    /// non-string identifier names nothing a delete can address. An error is
    /// left for the outer parse to report, so a value already recorded stands.
    fn record<E>(&self, value: Result<serde_json::Value, E>) {
        let Ok(serde_json::Value::String(text)) = value else {
            return;
        };
        let mut record = self.found.take();
        record.observe_id_value(&text);
        self.found.set(record);
    }
}

#[cfg(test)]
mod tests {
    //! Streaming identifier recovery, including the truncation cases that
    //! motivated it.

    use rstest::rstest;

    use super::created_server_id;

    /// A complete document yields its identifier.
    #[test]
    fn a_complete_document_yields_its_id() {
        assert_eq!(
            created_server_id(br#"{"server":{"id":"srv-1","state":"stopped"}}"#).as_deref(),
            Some("srv-1")
        );
    }

    /// A body truncated after a complete identifier still exposes it, because
    /// the identifier arrives before the volumes a truncation is likely to cut.
    #[test]
    fn a_truncated_body_still_yields_a_complete_id() {
        assert_eq!(
            created_server_id(br#"{"server":{"id":"srv-1","state":"stopped","volumes":"#)
                .as_deref(),
            Some("srv-1")
        );
    }

    /// A blank identifier is not a usable identifier: a delete aimed at it
    /// would address no server, so it must be reported as absent.
    #[rstest]
    #[case::empty(br#"{"server":{"id":"","state":42}}"#)]
    #[case::blank(br#"{"server":{"id":"   ","state":42}}"#)]
    fn a_blank_id_yields_none(#[case] body: &[u8]) {
        assert_eq!(created_server_id(body), None);
    }

    /// A body truncated inside the identifier does not name a server.
    #[rstest]
    #[case::mid_value(br#"{"server":{"id":"srv-"#)]
    #[case::before_key(br#"{"server":{"id"#)]
    #[case::no_server(br#"{"other":"value""#)]
    fn a_body_truncated_before_the_id_yields_none(#[case] body: &[u8]) {
        assert_eq!(created_server_id(body), None);
    }

    /// An identifier that is not exactly one safe URL path segment is refused
    /// rather than trimmed or encoded, because changing it could make the
    /// DELETE target a different server.
    #[rstest]
    #[case::leading(br#"{"server":{"id":" srv-a","state":42}}"#)]
    #[case::trailing(br#"{"server":{"id":"srv-a ","state":42}}"#)]
    #[case::internal_space(br#"{"server":{"id":"srv a","state":42}}"#)]
    #[case::path_separator(br#"{"server":{"id":"srv/a","state":42}}"#)]
    #[case::percent(br#"{"server":{"id":"srv%2Fa","state":42}}"#)]
    fn an_unsafe_id_yields_none(#[case] body: &[u8]) {
        assert_eq!(created_server_id(body), None);
    }

    /// A non-string identifier names nothing a delete can address, so the scan
    /// skips it rather than reporting a value it cannot use.
    #[test]
    fn a_non_string_id_yields_none() {
        assert_eq!(
            created_server_id(br#"{"server":{"id":42,"state":42}}"#),
            None
        );
    }

    /// The scan ignores nested objects while looking for `server`, so a
    /// similarly shaped value elsewhere cannot be mistaken for the identifier.
    #[test]
    fn a_nested_lookalike_is_not_the_id() {
        assert_eq!(
            created_server_id(br#"{"image":{"server":{"id":"img-1"}},"server":{"state":42}}"#),
            None
        );
    }

    /// A body that is not JSON at all yields no identifier.
    #[test]
    fn a_non_json_body_yields_none() {
        assert_eq!(created_server_id(b"<html>bad gateway</html>"), None);
    }

    /// Two distinct identifiers do not establish which server was allocated,
    /// so recovery names none and no delete can target the wrong one.
    #[test]
    fn duplicate_ids_yield_none() {
        assert_eq!(
            created_server_id(br#"{"server":{"id":"srv-a","id":"srv-b","state":"stopped"}}"#),
            None
        );
    }

    /// A second `id` field makes the identity ambiguous even when its value
    /// is null, blank, or truncated rather than a second string.
    #[rstest]
    #[case::string_then_null(br#"{"server":{"id":"srv-a","id":null,"state":"stopped"}}"#)]
    #[case::string_then_blank(br#"{"server":{"id":"srv-a","id":"   ","state":"stopped"}}"#)]
    #[case::null_then_string(br#"{"server":{"id":null,"id":"srv-a","state":"stopped"}}"#)]
    #[case::repeated_string(br#"{"server":{"id":"srv-a","id":"srv-a","state":"stopped"}}"#)]
    #[case::truncated_duplicate(br#"{"server":{"id":"srv-a","id":"srv-"#)]
    fn a_conflicting_id_field_yields_none(#[case] body: &[u8]) {
        assert_eq!(created_server_id(body), None);
    }

    /// Two `server` objects are equally ambiguous, whichever order they appear
    /// in and even when one names no identifier at all.
    #[rstest]
    #[case::distinct(br#"{"server":{"id":"srv-a"},"server":{"id":"srv-b"}}"#)]
    #[case::blank_then_named(br#"{"server":{"id":""},"server":{"id":"srv-b"}}"#)]
    fn duplicate_server_objects_yield_none(#[case] body: &[u8]) {
        assert_eq!(created_server_id(body), None);
    }

    /// Repeating the same identifier under a second `server` object is still
    /// two objects claiming to be the response's server, so it is ambiguous.
    #[test]
    fn a_repeated_server_object_is_ambiguous() {
        assert_eq!(
            created_server_id(br#"{"server":{"id":"srv-a"},"server":{"id":"srv-a"}}"#),
            None
        );
    }
}
