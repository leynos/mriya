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
