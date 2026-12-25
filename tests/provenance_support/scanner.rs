//! Import-aware scanner for provenance's forbidden adapter dependencies.
//!
//! Tokens drop comments, string literals and unrelated punctuation, and the
//! recursive use-tree parser expands grouped imports so `use crate::{sync::X}`
//! is detected alongside direct paths and inline `crate::sync` references.
//! Raw identifiers (`r#sync`) are normalized to their identifier text, and
//! `super`-relative paths are resolved against the module the source file
//! belongs to, so `use super::sync::X` at the provenance root cannot evade the
//! boundary.

#[path = "scanner/path_resolver.rs"]
mod path_resolver;
#[path = "scanner/scopes.rs"]
mod scopes;
#[path = "scanner/tokenizer.rs"]
mod tokenizer;

pub(super) use path_resolver::forbidden_path;
use scopes::effective_modules;
use tokenizer::{Token, tokenize};

/// The forbidden adapter modules and the labels this guard reports.
pub(super) const FORBIDDEN: &[(&str, &str)] = &[
    ("sync", "crate::sync"),
    ("scaleway", "crate::scaleway"),
    ("janitor", "crate::janitor"),
    ("cli", "crate::cli"),
];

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

/// Returns every path imported by `use` declarations in `tokens`, paired with
/// the index of the `use` token that declares it.
fn imported_paths(tokens: &[Token]) -> Vec<(usize, Vec<String>)> {
    let mut paths = Vec::new();
    let mut prefix = Vec::new();
    let mut cursor = 0;
    while cursor < tokens.len() {
        if matches!(tokens.get(cursor), Some(Token::Ident(word)) if word == "use") {
            let declaration = cursor;
            cursor += 1;
            let mut declared = Vec::new();
            parse_use_tree(tokens, &mut cursor, &mut prefix, &mut declared);
            paths.extend(declared.into_iter().map(|path| (declaration, path)));
        }
        cursor += 1;
    }
    paths
}

/// Returns the reported name for a forbidden adapter module.
pub(super) fn forbidden_module(module: &str) -> Option<&'static str> {
    FORBIDDEN
        .iter()
        .find_map(|(name, label)| (*name == module).then_some(*label))
}

/// Parses one path from `tokens` starting at `index`, stopping at anything
/// that cannot continue an identifier-separated path.
fn path_at(tokens: &[Token], index: usize) -> Option<Vec<String>> {
    let mut segments = Vec::new();
    let mut cursor = index;
    while let Some(Token::Ident(segment)) = tokens.get(cursor) {
        segments.push(segment.clone());
        cursor += 1;
        match tokens.get(cursor) {
            Some(Token::PathSep) => cursor += 1,
            _ => break,
        }
    }
    (!segments.is_empty()).then_some(segments)
}

/// Returns the forbidden name for an inline path starting at `index`, if any.
///
/// Only paths rooted at `crate`, `self` or `super` are adapter paths; an
/// ordinary local identifier sequence is ignored.
fn forbidden_at(tokens: &[Token], index: usize, module: &[String]) -> Option<&'static str> {
    let Token::Ident(root) = tokens.get(index)? else {
        return None;
    };
    if !matches!(root.as_str(), "crate" | "self" | "super") {
        return None;
    }
    let path = path_at(tokens, index)?;
    forbidden_path(&path, module)
}

/// Returns the forbidden names `source` imports or names directly.
///
/// `module` is the source file's module path, excluding the crate root, and
/// is used to resolve `super`-relative paths. For example, a file in the
/// provenance root passes `&["provenance"]`.
pub(super) fn forbidden_in(source: &str, module_path: &[&str]) -> Vec<&'static str> {
    let module = module_path
        .iter()
        .map(|segment| (*segment).to_owned())
        .collect::<Vec<_>>();
    let tokens = tokenize(source);
    let modules = effective_modules(&tokens, &module);
    let mut found = imported_paths(&tokens)
        .iter()
        .filter_map(|(index, path)| forbidden_path(path, modules.get(*index)?))
        .collect::<Vec<_>>();
    found.extend(
        tokens
            .iter()
            .enumerate()
            .filter_map(|(index, _)| forbidden_at(&tokens, index, modules.get(index)?)),
    );
    FORBIDDEN
        .iter()
        .filter_map(|(_, label)| found.contains(label).then_some(*label))
        .collect()
}
