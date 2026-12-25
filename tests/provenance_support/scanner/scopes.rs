//! Module scopes in effect at each token of a scanned source file.
//!
//! Paths rooted at `super` resolve against the module that encloses them. A
//! file's own module path covers code outside any inline module; an inline
//! `mod child { ... }` adds a segment for the code inside its braces, so the
//! scanner tracks those braces to resolve ancestor-relative imports correctly.

use super::tokenizer::Token;

/// Returns the module path in effect for each token in `tokens`.
///
/// `base` is the file's module path excluding the crate root, so
/// `src/provenance/mod.rs` passes `["provenance"]`. Entry `i` is the path that
/// a `use` or inline path at token `i` resolves against.
pub(super) fn effective_modules(tokens: &[Token], base: &[String]) -> Vec<Vec<String>> {
    let mut active = base.to_vec();
    // `Some(name)` marks an inline module's brace; `None` marks any other.
    let mut braces: Vec<Option<String>> = Vec::new();
    let mut modules = Vec::with_capacity(tokens.len());
    for (index, _) in tokens.iter().enumerate() {
        match tokens.get(index) {
            Some(Token::OpenBrace) => {
                let name = inline_module_name(tokens, index);
                if let Some(module_name) = &name {
                    active.push(module_name.clone());
                }
                braces.push(name);
            }
            Some(Token::CloseBrace) => {
                if let Some(Some(module_name)) = braces.pop()
                    && active.last() == Some(&module_name)
                {
                    // Valid Rust balances braces, so this is the segment pushed
                    // by the matching opening brace; the equality guard keeps
                    // malformed input from removing a base segment.
                    active.pop();
                }
            }
            _ => {}
        }
        modules.push(active.clone());
    }
    modules
}

/// Returns the name of the inline module whose opening brace is at `brace`.
fn inline_module_name(tokens: &[Token], brace: usize) -> Option<String> {
    let Some(Token::Ident(name)) = brace.checked_sub(1).and_then(|index| tokens.get(index)) else {
        return None;
    };
    let is_module = matches!(
        brace.checked_sub(2).and_then(|index| tokens.get(index)),
        Some(Token::Ident(keyword)) if keyword == "mod"
    );
    is_module.then(|| name.clone())
}
