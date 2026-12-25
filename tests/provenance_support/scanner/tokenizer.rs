//! Tokenizing Rust source down to the identifiers and punctuation import paths use.
//!
//! Comments, string literals, character literals and unrelated punctuation are
//! dropped, and raw identifiers are normalized to their identifier text.

/// Tokens that matter when reading Rust import paths.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Token {
    Ident(String),
    PathSep,
    OpenBrace,
    CloseBrace,
    Comma,
    Star,
    Semi,
}

/// Advances past a nested block comment starting at `start`.
fn skip_block_comment(bytes: &[u8], start: usize) -> usize {
    let mut index = start + 2;
    let mut depth = 1_u32;
    while index + 1 < bytes.len() && depth > 0 {
        if starts_with(bytes, index, b"/*") {
            depth += 1;
            index += 2;
        } else if starts_with(bytes, index, b"*/") {
            depth -= 1;
            index += 2;
        } else {
            index += 1;
        }
    }
    index
}

/// Returns whether `needle` starts at byte `index`.
fn starts_with(bytes: &[u8], index: usize, needle: &[u8]) -> bool {
    bytes
        .get(index..)
        .is_some_and(|tail| tail.starts_with(needle))
}

/// Returns the index after the next newline at or after `index`, or the end.
fn line_end(bytes: &[u8], index: usize) -> usize {
    bytes
        .get(index..)
        .and_then(|tail| tail.iter().position(|byte| *byte == b'\n'))
        .map_or(bytes.len(), |at| index + at + 1)
}

/// Advances past a raw string whose body starts at `start`, returning the
/// index after its closing delimiter.
fn skip_raw_string(bytes: &[u8], start: usize, hashes: usize) -> usize {
    let mut index = start;
    while index < bytes.len() {
        if bytes.get(index) == Some(&b'"') && raw_string_closes(bytes, index + 1, hashes) {
            return index + 1 + hashes;
        }
        index += 1;
    }
    bytes.len()
}

/// Returns whether `hashes` `#` bytes begin at `start`.
fn raw_string_closes(bytes: &[u8], start: usize, hashes: usize) -> bool {
    bytes
        .get(start..start + hashes)
        .is_some_and(|tail| tail.iter().all(|byte| *byte == b'#'))
}

/// Advances past a quoted string literal starting at `start`.
fn skip_quoted_string(bytes: &[u8], start: usize) -> usize {
    let mut index = start + 1;
    while let Some(byte) = bytes.get(index) {
        match byte {
            b'\\' => index += 2,
            b'"' => return index + 1,
            _ => index += 1,
        }
    }
    bytes.len()
}

/// Returns the body start and hash count when a raw string begins at `index`.
fn raw_string_body(bytes: &[u8], index: usize) -> Option<(usize, usize)> {
    let mut cursor = index;
    if matches!(bytes.get(cursor), Some(b'b' | b'c')) {
        cursor += 1;
    }
    if bytes.get(cursor) != Some(&b'r') {
        return None;
    }
    cursor += 1;
    let hashes = bytes
        .get(cursor..)
        .unwrap_or_default()
        .iter()
        .take_while(|byte| **byte == b'#')
        .count();
    (bytes.get(cursor + hashes) == Some(&b'"')).then_some((cursor + hashes + 1, hashes))
}

/// Advances past a character literal when one starts at `index`.
fn skip_char(bytes: &[u8], index: usize) -> Option<usize> {
    if bytes.get(index) != Some(&b'\'') {
        return None;
    }
    let mut cursor = index + 1;
    if bytes.get(cursor) == Some(&b'\\') {
        cursor += 2;
    } else {
        cursor += 1;
    }
    (bytes.get(cursor) == Some(&b'\'')).then_some(cursor + 1)
}

/// Splits source into the tokens that can form an import path, dropping
/// comments, strings, character literals and unrelated punctuation.
pub(super) fn tokenize(source: &str) -> Vec<Token> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if starts_with(bytes, index, b"//") {
            index = line_end(bytes, index);
        } else if starts_with(bytes, index, b"/*") {
            index = skip_block_comment(bytes, index);
        } else if let Some((body, hashes)) = raw_string_body(bytes, index) {
            index = skip_raw_string(bytes, body, hashes);
        } else if bytes.get(index) == Some(&b'"') {
            index = skip_quoted_string(bytes, index);
        } else if let Some(next) = skip_char(bytes, index) {
            index = next;
        } else if starts_with(bytes, index, b"::") {
            tokens.push(Token::PathSep);
            index += 2;
        } else {
            index = tokenize_one(source, bytes, index, &mut tokens);
        }
    }
    tokens
}

/// Tokenizes one identifier or punctuation mark at `index`.
fn tokenize_one(source: &str, bytes: &[u8], index: usize, tokens: &mut Vec<Token>) -> usize {
    let byte = bytes.get(index).copied().unwrap_or(0);
    let punctuation = match byte {
        b'{' => Some(Token::OpenBrace),
        b'}' => Some(Token::CloseBrace),
        b',' => Some(Token::Comma),
        b';' => Some(Token::Semi),
        b'*' => Some(Token::Star),
        _ => None,
    };
    if let Some(token) = punctuation {
        tokens.push(token);
        return index + 1;
    }
    if byte.is_ascii_alphabetic() || byte == b'_' {
        // A raw identifier is `r#name`; the `r#` prefix is not part of the
        // identifier's name, so emit one token normalized to `name`.
        let raw_prefix = starts_with(bytes, index, b"r#")
            && bytes
                .get(index + 2)
                .is_some_and(|next| next.is_ascii_alphabetic() || *next == b'_');
        let start = if raw_prefix { index + 2 } else { index };
        let end = bytes
            .get(start..)
            .and_then(|tail| {
                tail.iter().position(|candidate| {
                    !(candidate.is_ascii_alphanumeric() || *candidate == b'_')
                })
            })
            .map_or(bytes.len(), |at| start + at);
        let ident = bytes.get(start..end).unwrap_or_default();
        tokens.push(Token::Ident(String::from_utf8_lossy(ident).into_owned()));
        return end;
    }
    let width = source
        .get(index..)
        .and_then(|rest| rest.chars().next())
        .map_or(1, char::len_utf8);
    index + width
}
