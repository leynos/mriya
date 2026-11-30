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
/// A blank identifier is reported as absent, because a cleanup delete aimed at
/// it would address no server.
///
/// For example, a body carrying every expected field except one yields the
/// identifier, a body truncated after the identifier still yields it, and a
/// body that is not JSON at all yields `None`.
pub(in crate::scaleway) fn created_server_id(body: &[u8]) -> Option<String> {
    let found = Cell::new(None);
    let mut deserializer = serde_json::Deserializer::from_slice(body);
    // A parse failure before `server.id` completes leaves `found` untouched;
    // any failure after it cannot erase a value already recorded.
    let scan = ServerIdSeed { found: &found }.deserialize(&mut deserializer);
    drop(scan);
    found
        .into_inner()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
}

/// Streams a create response until `server.id` has been read.
struct ServerIdSeed<'a> {
    /// Receives the identifier. A `Cell` because serde's visitor takes `&self`.
    found: &'a Cell<Option<String>>,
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
            map.next_value_seed(ServerInnerSeed { found: self.found })?;
        }
        Ok(())
    }
}

/// Reads a `server` object, recording a string `id` as soon as it appears.
struct ServerInnerSeed<'a> {
    /// Receives the identifier the moment it completes.
    found: &'a Cell<Option<String>>,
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
        if let Ok(serde_json::Value::String(text)) = value {
            self.found.set(Some(text));
        }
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
}
