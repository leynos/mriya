//! Import-aware scanner for provenance's forbidden adapter dependencies.
//!
//! Tokens drop comments, string literals and unrelated punctuation, and the
//! recursive use-tree parser expands grouped imports so `use crate::{sync::X}`
//! is detected alongside direct paths and inline `crate::sync` references.

/// The forbidden adapter modules and the labels this guard reports.
const FORBIDDEN: &[(&str, &str)] = &[
    ("sync", "crate::sync"),
    ("scaleway", "crate::scaleway"),
    ("janitor", "crate::janitor"),
    ("cli", "crate::cli"),
];

/// Tokens that matter when reading Rust import paths.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Token {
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
fn tokenize(source: &str) -> Vec<Token> {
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
        let end = bytes
            .get(index..)
            .and_then(|tail| {
                tail.iter().position(|candidate| {
                    !(candidate.is_ascii_alphanumeric() || *candidate == b'_')
                })
            })
            .map_or(bytes.len(), |at| index + at);
        let ident = bytes.get(index..end).unwrap_or_default();
        tokens.push(Token::Ident(String::from_utf8_lossy(ident).into_owned()));
        return end;
    }
    let width = source
        .get(index..)
        .and_then(|rest| rest.chars().next())
        .map_or(1, char::len_utf8);
    index + width
}

/// Records the import path in `prefix`, then truncates back to `base`.
fn record_path(prefix: &mut Vec<String>, base: usize, paths: &mut Vec<Vec<String>>) {
    paths.push(prefix.clone());
    prefix.truncate(base);
}

/// What follows a parsed import path segment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SegmentStep {
    /// Another path segment follows.
    Continue,
    /// The path ends here.
    Stop,
    /// A brace-delimited group follows.
    Group,
}

/// Decides what follows the separator after a path segment.
fn step_after_separator(tokens: &[Token], cursor: &mut usize) -> SegmentStep {
    match tokens.get(*cursor) {
        Some(Token::Ident(_)) => SegmentStep::Continue,
        Some(Token::OpenBrace) => SegmentStep::Group,
        Some(Token::Star) => {
            *cursor += 1;
            SegmentStep::Stop
        }
        _ => SegmentStep::Stop,
    }
}

/// Decides what follows a path segment.
fn step_after_segment(tokens: &[Token], cursor: &mut usize) -> SegmentStep {
    match tokens.get(*cursor) {
        Some(Token::PathSep) => {
            *cursor += 1;
            step_after_separator(tokens, cursor)
        }
        Some(Token::OpenBrace) => SegmentStep::Group,
        _ => SegmentStep::Stop,
    }
}

/// Parses the segments and optional nested group of one use-tree item.
fn parse_use_segments(
    tokens: &[Token],
    cursor: &mut usize,
    prefix: &mut Vec<String>,
    paths: &mut Vec<Vec<String>>,
) {
    while let Some(Token::Ident(segment)) = tokens.get(*cursor) {
        if segment == "as" {
            return;
        }
        prefix.push(segment.clone());
        *cursor += 1;
        match step_after_segment(tokens, cursor) {
            SegmentStep::Continue => {}
            SegmentStep::Stop => return,
            SegmentStep::Group => {
                parse_use_group(tokens, cursor, prefix, paths);
                return;
            }
        }
    }
}

/// Skips `as alias` when one follows an import path.
fn consume_alias(tokens: &[Token], cursor: &mut usize) {
    if matches!(tokens.get(*cursor), Some(Token::Ident(alias)) if alias == "as") {
        *cursor += 1;
        if matches!(tokens.get(*cursor), Some(Token::Ident(_))) {
            *cursor += 1;
        }
    }
}

/// Parses one use-tree item, which may contain nested groups.
fn parse_use_tree(
    tokens: &[Token],
    cursor: &mut usize,
    prefix: &mut Vec<String>,
    paths: &mut Vec<Vec<String>>,
) {
    let base = prefix.len();
    if matches!(tokens.get(*cursor), Some(Token::PathSep)) {
        *cursor += 1;
    }
    parse_use_segments(tokens, cursor, prefix, paths);
    consume_alias(tokens, cursor);
    record_path(prefix, base, paths);
}

/// Parses a brace-delimited use group under the current `prefix`.
fn parse_use_group(
    tokens: &[Token],
    cursor: &mut usize,
    prefix: &mut Vec<String>,
    paths: &mut Vec<Vec<String>>,
) {
    let base = prefix.len();
    *cursor += 1;
    loop {
        match tokens.get(*cursor) {
            None => break,
            Some(Token::CloseBrace) => {
                *cursor += 1;
                break;
            }
            Some(Token::Comma) => *cursor += 1,
            Some(_) => {
                parse_use_tree(tokens, cursor, prefix, paths);
                prefix.truncate(base);
                match tokens.get(*cursor) {
                    Some(Token::Comma) => *cursor += 1,
                    Some(Token::CloseBrace) => {
                        *cursor += 1;
                        break;
                    }
                    _ => break,
                }
            }
        }
    }
    prefix.truncate(base);
}

/// Returns every path imported by `use` declarations in `tokens`.
fn imported_paths(tokens: &[Token]) -> Vec<Vec<String>> {
    let mut paths = Vec::new();
    let mut prefix = Vec::new();
    let mut cursor = 0;
    while cursor < tokens.len() {
        if matches!(tokens.get(cursor), Some(Token::Ident(word)) if word == "use") {
            cursor += 1;
            parse_use_tree(tokens, &mut cursor, &mut prefix, &mut paths);
        }
        cursor += 1;
    }
    paths
}

/// Returns the reported name for a forbidden adapter module.
fn forbidden_module(module: &str) -> Option<&'static str> {
    FORBIDDEN
        .iter()
        .find_map(|(name, label)| (*name == module).then_some(*label))
}

/// Returns the reported name when a path roots at a forbidden adapter module.
fn forbidden_path(path: &[String]) -> Option<&'static str> {
    if path.first().map(String::as_str) != Some("crate") {
        return None;
    }
    path.get(1).and_then(|module| forbidden_module(module))
}

/// Returns the reported name for a direct `crate::module` token sequence.
fn forbidden_window(window: &[Token]) -> Option<&'static str> {
    let [Token::Ident(root), Token::PathSep, Token::Ident(module)] = window else {
        return None;
    };
    if root != "crate" {
        return None;
    }
    forbidden_module(module)
}

/// Returns the forbidden names `source` imports or names directly.
pub(super) fn forbidden_in(source: &str) -> Vec<&'static str> {
    let tokens = tokenize(source);
    let mut found = imported_paths(&tokens)
        .iter()
        .filter_map(|path| forbidden_path(path))
        .collect::<Vec<_>>();
    found.extend(tokens.windows(3).filter_map(forbidden_window));
    FORBIDDEN
        .iter()
        .filter_map(|(_, label)| found.contains(label).then_some(*label))
        .collect()
}
