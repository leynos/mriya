//! Shared fixtures for the expiry-sweep tests.

/// Returns a server-detail payload with a local root and a Block Storage cache.
pub(super) fn expired_server_detail() -> String {
    // The CLI returns the server without the API envelope, with volumes as a
    // list rather than a keyed map.
    String::from(concat!(
        r#"{"id":"srv-expired","Volumes":["#,
        r#"{"id":"vol-root","boot":true,"volume_type":"l_ssd"},"#,
        r#"{"id":"vol-cache","boot":false,"volume_type":"sbs_volume"}]}"#
    ))
}
