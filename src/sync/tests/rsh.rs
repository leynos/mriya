//! Tests for rsync remote-shell encoding.
//!
//! The encoder is checked against a reference implementation of rsync's own
//! parser rather than against its own assumptions: named cases pin the
//! characters that have meaning to rsync, and a property test covers arbitrary
//! non-NUL token vectors.

use proptest::prelude::*;
use rstest::rstest;

use super::super::util::{DecodeError, decode_remote_shell, encode_remote_shell};

/// Tokens containing every character class that matters to rsync's parser
/// survive one encode/decode round trip.
#[rstest]
#[case::plain("ssh")]
#[case::leading_dash("-o")]
#[case::spaces("/keys/key with spaces")]
#[case::tabs("/keys/key\twith\ttabs")]
#[case::single_quotes("/keys/it's a key")]
#[case::embedded_double_quote("/keys/a\"b")]
#[case::trailing_double_quote("/keys/a\"")]
#[case::doubled_double_quote("/keys/\"\"")]
#[case::backslashes("/keys/back\\slash")]
#[case::backslash_before_quote("/keys/back\\\"slash")]
#[case::proxy_command("/keys/k -o ProxyCommand=touch /tmp/mriya-marker")]
#[case::newline("/keys/line\nbreak")]
#[case::empty("")]
fn a_token_round_trips_through_rsync_quoting(#[case] token: &str) {
    let encoded = encode_remote_shell(&[token]);
    let decoded = decode_remote_shell(&encoded).expect("the encoded token should parse");

    assert_eq!(decoded, vec![String::from(token)]);
}

/// Pins the wire format: one double-quoted token per element, joined by single
/// spaces.
#[test]
fn encoding_wraps_every_token_in_double_quotes() {
    let encoded = encode_remote_shell(&["ssh", "-p", "2222", "/key with space"]);

    assert_eq!(encoded, "\"ssh\" \"-p\" \"2222\" \"/key with space\"");
}

/// rsync splits on spaces only, so a tab outside quotes stays in one token.
#[test]
fn the_reference_decoder_splits_on_spaces_only() {
    let decoded = decode_remote_shell("a\tb c").expect("the string should parse");

    assert_eq!(decoded, vec![String::from("a\tb"), String::from("c")]);
}

/// Doubled quotes are literals, single quotes delimit like double quotes, and
/// backslashes are ordinary characters.
#[test]
fn the_reference_decoder_honours_rsync_quote_rules() {
    let decoded =
        decode_remote_shell("\"a\"\"b\" 'c d' \"e\\f\"").expect("the string should parse");

    assert_eq!(
        decoded,
        vec![
            String::from("a\"b"),
            String::from("c d"),
            String::from("e\\f")
        ]
    );
}

/// An opening quote with no partner is a syntax error in rsync, so the
/// reference decoder reports it rather than inventing a token.
#[rstest]
#[case::double("\"unterminated", '"')]
#[case::single("'unterminated", '\'')]
fn the_reference_decoder_rejects_an_unmatched_quote(#[case] encoded: &str, #[case] quote: char) {
    assert_eq!(
        decode_remote_shell(encoded),
        Err(DecodeError::UnmatchedQuote { quote })
    );
}

/// Generates a string that cannot contain NUL.
///
/// rsync receives the command as a C string, so a NUL byte terminates it and
/// no encoding can round-trip a token containing one.
fn non_nul_text() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        any::<char>().prop_filter("a NUL cannot survive rsync's C string", |character| {
            *character != '\0'
        }),
        0..12,
    )
    .prop_map(|characters| characters.into_iter().collect())
}

proptest! {
    /// Arbitrary token vectors survive one round trip through the encoder and
    /// rsync's parsing rules.
    #[test]
    fn arbitrary_token_vectors_round_trip(
        tokens in proptest::collection::vec(non_nul_text(), 0..6)
    ) {
        let encoded = encode_remote_shell(&tokens);
        let decoded = decode_remote_shell(&encoded)
            .expect("encoded tokens should parse");

        prop_assert_eq!(decoded, tokens);
    }
}
