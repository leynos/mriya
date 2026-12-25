//! Resolving import paths to the adapter modules the provenance guard forbids.

use super::forbidden_module;

/// Resolves a path's segments against the module the source file belongs to.
///
/// `module` is the module path of the file, starting with `provenance` and
/// omitting the crate root name. For example, `src/provenance/mod.rs` is
/// `["provenance"]`, so `super::sync` resolves to `["sync"]`, while the same
/// path in `src/provenance/child.rs` resolves to `["provenance", "sync"]`.
/// Paths rooted at `self` or another name are returned unchanged; a path with
/// more `super` segments than the module has is unresolvable and yields `None`.
fn resolve_path(path: &[String], module: &[String]) -> Option<Vec<String>> {
    let root = path.first().map(String::as_str)?;
    match root {
        "crate" => Some(path.get(1..).unwrap_or_default().to_vec()),
        "self" => {
            let mut resolved = module.to_vec();
            resolved.extend(path.get(1..).unwrap_or_default().iter().cloned());
            Some(resolved)
        }
        "super" => {
            let mut depth = 0;
            let mut rest = path;
            while rest.first().map(String::as_str) == Some("super") {
                depth += 1;
                rest = rest.get(1..).unwrap_or_default();
            }
            let keep = module.len().checked_sub(depth)?;
            let mut resolved = module.get(..keep).unwrap_or_default().to_vec();
            resolved.extend(rest.iter().cloned());
            Some(resolved)
        }
        _ => Some(path.to_vec()),
    }
}

/// Returns the reported name when a path reaches a forbidden adapter module.
pub(crate) fn forbidden_path(path: &[String], module: &[String]) -> Option<&'static str> {
    let resolved = resolve_path(path, module)?;
    resolved.first().and_then(|name| forbidden_module(name))
}
