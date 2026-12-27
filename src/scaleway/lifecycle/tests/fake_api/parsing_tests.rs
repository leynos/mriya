//! Unit tests for decoding the fake API's framed HTTP request bodies.
//!
//! The frame reader returns raw body bytes so a split multibyte character is
//! never decoded before the declared length has arrived. These cases pin that
//! parsing decodes the complete body and reports invalid UTF-8 as a parse
//! error.

use super::parse_request;

/// A minimal request header block for the parser.
const HEADERS: &str = "POST /instance/v1/zones/zone/servers HTTP/1.1\r\nHost: test";

/// A valid UTF-8 JSON body decodes into the parsed payload.
#[test]
fn a_valid_utf8_body_is_decoded() {
    let request = parse_request(HEADERS, b"{\"price\":\"\xe2\x82\xac\"}")
        .expect("a valid request must parse");

    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/instance/v1/zones/zone/servers");
    let price = request
        .body
        .get("price")
        .and_then(serde_json::Value::as_str);
    assert_eq!(price, Some("\u{20ac}"));
}

/// An empty body is absent rather than a decoding failure.
#[test]
fn an_empty_body_parses_as_null() {
    let request = parse_request(HEADERS, b"").expect("an empty body must parse");

    assert!(request.body.is_null());
}

/// Invalid UTF-8 is a parse error naming the body decoding failure.
#[test]
fn an_invalid_utf8_body_is_a_parse_error() {
    let error = parse_request(HEADERS, &[0xff, 0xfe])
        .err()
        .expect("invalid UTF-8 must fail parsing");
    let message = format!("{error:#}");

    assert!(
        message.contains("not valid UTF-8"),
        "the parse error must identify the decoding failure: {message}"
    );
}
