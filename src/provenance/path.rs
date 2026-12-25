//! Lossless tree paths.
//!
//! A tree can contain a file name that is not valid UTF-8, and the digest must
//! still describe it exactly. Every path is therefore kept as raw bytes while
//! the tree is walked and sorted; only the manifest representation encodes a
//! non-UTF-8 path, as lowercase hex, with a marker that says so.

use std::ffi::OsStr;

/// A path inside a staged tree, as raw bytes.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct TreePath {
    /// Raw path bytes, with `/` separators.
    bytes: Vec<u8>,
}

impl TreePath {
    /// Creates the empty path at a tree root.
    pub(crate) const fn root() -> Self { Self { bytes: Vec::new() } }

    /// Appends one entry name below this path.
    pub(crate) fn join(&self, name: &OsStr) -> Self {
        let name_bytes = os_bytes(name);
        let mut bytes = Vec::with_capacity(self.bytes.len() + 1 + name_bytes.len());
        if !self.bytes.is_empty() {
            bytes.extend_from_slice(&self.bytes);
            bytes.push(b'/');
        }
        bytes.extend_from_slice(&name_bytes);
        Self { bytes }
    }

    /// Encodes this path for the manifest.
    ///
    /// Valid UTF-8 is recorded as text. Anything else is recorded as lowercase
    /// hex with the marker returned as `true`, so a reader can recover the
    /// exact bytes and a textual path can never be confused with an encoded
    /// one.
    pub(crate) fn encode(&self) -> (String, bool) { encode_bytes(&self.bytes) }

    /// Renders this path for a human-readable error.
    pub(crate) fn display(&self) -> String {
        let (text, is_hex) = self.encode();
        if is_hex { format!("0x{text}") } else { text }
    }
}

/// Encodes raw bytes losslessly for the manifest.
///
/// Valid UTF-8 becomes text; anything else becomes lowercase hex with `true`
/// as the marker. The same rule applies to a path and to a symlink target.
pub(crate) fn encode_bytes(bytes: &[u8]) -> (String, bool) {
    std::str::from_utf8(bytes).map_or_else(
        |_| (hex_bytes(bytes), true),
        |text| (text.to_owned(), false),
    )
}

/// Decodes a manifest path back to its raw bytes.
///
/// This is the inverse of [`encode_bytes`]: text is its own bytes, while a hex
/// encoding is parsed back to the original byte string. Returns `None` when
/// the hex text is malformed.
pub(super) fn decode_bytes(text: &str, is_hex: bool) -> Option<Vec<u8>> {
    if !is_hex {
        return Some(text.as_bytes().to_vec());
    }
    decode_hex(text)
}

/// Parses an even-length, lowercase or uppercase hexadecimal string.
fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let (pairs, remainder) = text.as_bytes().as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    pairs
        .iter()
        .map(|&[high, low]| Some((hex_value(high)? << 4) | hex_value(low)?))
        .collect()
}

/// Returns the value of one hexadecimal digit.
const fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Returns the raw bytes of an [`OsStr`].
///
/// On Unix this is the operating system's own byte sequence. Other platforms
/// have no byte-level path API, so they use the lossy textual form.
pub(crate) fn os_bytes(value: &OsStr) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        value.as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        value.to_string_lossy().into_owned().into_bytes()
    }
}

/// Renders bytes as lowercase hex.
fn hex_bytes(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(hex_digit(byte >> 4));
        text.push(hex_digit(byte & 0x0f));
    }
    text
}

/// Returns the lowercase hex digit for a nibble.
const fn hex_digit(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        _ => (b'a' + (nibble - 10)) as char,
    }
}

/// Recovers the raw bytes of a path Git may have quoted.
///
/// Git quotes a path containing a quote, a backslash, a control character or
/// (with `core.quotePath`) a byte outside ASCII, and renders the bytes as
/// C-style escapes. An unquoted path is already plain ASCII and is used as
/// written.
pub(super) fn unquote_git_path(path: &str) -> Vec<u8> {
    let Some(inner) = path
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    else {
        return path.as_bytes().to_vec();
    };
    let mut bytes = Vec::with_capacity(inner.len());
    let mut characters = inner.as_bytes().iter();
    while let Some(&character) = characters.next() {
        if character != b'\\' {
            bytes.push(character);
            continue;
        }
        let Some(&escape) = characters.next() else {
            break;
        };
        match escape {
            b'a' => bytes.push(0x07),
            b'b' => bytes.push(0x08),
            b't' => bytes.push(b'\t'),
            b'n' => bytes.push(b'\n'),
            b'v' => bytes.push(0x0b),
            b'f' => bytes.push(0x0c),
            b'r' => bytes.push(b'\r'),
            b'"' => bytes.push(b'"'),
            b'\\' => bytes.push(b'\\'),
            b'0'..=b'7' => push_octal(&mut bytes, escape, &mut characters),
            other => bytes.push(other),
        }
    }
    bytes
}

/// Consumes up to two more octal digits and appends the decoded byte.
fn push_octal<'a>(bytes: &mut Vec<u8>, first: u8, characters: &mut impl Iterator<Item = &'a u8>) {
    let mut value = first - b'0';
    for _ in 0..2 {
        let Some(&next) = characters.next() else {
            break;
        };
        if !matches!(next, b'0'..=b'7') {
            break;
        }
        value = (value << 3) | (next - b'0');
    }
    bytes.push(value);
}

#[cfg(test)]
mod tests {
    //! Lossless path encoding properties.

    use proptest::prelude::*;

    use super::{decode_bytes, encode_bytes};

    proptest! {
        /// Valid UTF-8 stays text; anything else is lowercase hex with the
        /// marker set; every input round-trips through the decoder.
        #[test]
        fn encoding_is_lossless_for_arbitrary_bytes(
            bytes in prop::collection::vec(any::<u8>(), 0..64),
        ) {
            let (text, is_hex) = encode_bytes(&bytes);
            if let Ok(valid) = std::str::from_utf8(&bytes) {
                prop_assert!(!is_hex);
                prop_assert_eq!(text.as_str(), valid);
            } else {
                prop_assert!(is_hex);
                prop_assert!(
                    text.bytes()
                        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
                );
            }
            let decoded = decode_bytes(&text, is_hex);
            prop_assert_eq!(decoded.as_deref(), Some(bytes.as_slice()));
        }

        /// Distinct inputs never share an encoding.
        #[test]
        fn distinct_bytes_encode_distinctly(
            first in prop::collection::vec(any::<u8>(), 0..32),
            second in prop::collection::vec(any::<u8>(), 0..32),
        ) {
            prop_assume!(first != second);
            prop_assert_ne!(encode_bytes(&first), encode_bytes(&second));
        }
    }
}
