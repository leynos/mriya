//! Filesystem globbing for system SSH configuration includes.
//!
//! OpenSSH expands each `Include` argument with `glob(3)`. System
//! configurations refer to configuration directories such as
//! `/etc/ssh/ssh_config.d/*.conf`, so the rewriter must expand the same
//! simple path patterns to discover the files it needs to copy. Directory
//! entries are visited in sorted order and a wildcard does not match a
//! leading dot, matching the default `glob(3)` behaviour.

use std::io;

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs_utf8::Dir};

/// Expands `pattern` into sorted matching paths that are readable files.
///
/// A literal path is checked directly. Wildcard components are expanded
/// component-by-component with sorted directory listings; a missing directory
/// yields no matches, as OpenSSH ignores a non-matching include.
///
/// # Errors
///
/// Returns an I/O error when a matching directory cannot be read for a reason
/// other than absence.
pub(super) fn expand(pattern: &str) -> io::Result<Vec<String>> {
    if !has_meta(pattern) {
        return Ok(literal_match(pattern));
    }
    let absolute = pattern.starts_with('/');
    let components: Vec<&str> = pattern
        .split('/')
        .filter(|component| !component.is_empty())
        .collect();
    let root = if absolute {
        Utf8PathBuf::from("/")
    } else {
        Utf8PathBuf::from(".")
    };
    let mut matches = Vec::new();
    expand_at(&root, &components, &mut matches)?;
    Ok(matches)
}

/// Returns whether `pattern` contains a glob metacharacter.
fn has_meta(pattern: &str) -> bool { pattern.chars().any(|ch| matches!(ch, '*' | '?' | '[')) }

/// Checks a literal path without a glob.
fn literal_match(pattern: &str) -> Vec<String> {
    if is_file(pattern) {
        vec![pattern.to_owned()]
    } else {
        Vec::new()
    }
}

/// Returns whether `path` opens as a regular file (or a symlink to one).
fn is_file(path: &str) -> bool {
    cap_std::fs_utf8::File::open_ambient(path, ambient_authority())
        .and_then(|file| file.metadata())
        .is_ok_and(|metadata| metadata.is_file())
}

/// Recursively expands remaining path `components` beneath `current`.
fn expand_at(current: &Utf8Path, components: &[&str], matches: &mut Vec<String>) -> io::Result<()> {
    let Some((component, remaining)) = components.split_first() else {
        let text = current.as_str();
        if is_file(text) {
            matches.push(text.to_owned());
        }
        return Ok(());
    };
    if !has_meta(component) {
        let next = current.join(component);
        return expand_at(&next, remaining, matches);
    }
    let entries = match Dir::open_ambient_dir(current, ambient_authority()) {
        Ok(dir) => dir,
        Err(error) if is_missing(&error) => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut names = Vec::new();
    for entry_result in entries.entries()? {
        let dir_entry = entry_result?;
        names.push(dir_entry.file_name()?);
    }
    names.sort();
    let matches_dot = component.starts_with('.');
    for name in names {
        if !matches_dot && name.starts_with('.') {
            continue;
        }
        if matches_component(component, &name) {
            expand_at(&current.join(&name), remaining, matches)?;
        }
    }
    Ok(())
}

/// Returns whether an ambient open failure means the path is absent.
fn is_missing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// Matches one path component against a simple glob component.
fn matches_component(pattern: &str, name: &str) -> bool {
    let pattern_chars: Vec<char> = pattern.chars().collect();
    let name_chars: Vec<char> = name.chars().collect();
    match_component_at(&pattern_chars, 0, &name_chars, 0)
}

/// Backtracking matcher over one component's pattern and text.
fn match_component_at(
    pattern: &[char],
    pat_index: usize,
    name: &[char],
    name_index: usize,
) -> bool {
    let Some(&token) = pattern.get(pat_index) else {
        return name_index == name.len();
    };
    if token == '*' {
        let mut index = name_index;
        loop {
            if match_component_at(pattern, pat_index + 1, name, index) {
                return true;
            }
            if index == name.len() {
                return false;
            }
            index += 1;
        }
    }
    let Some(&character) = name.get(name_index) else {
        return false;
    };
    match token {
        '?' => match_component_at(pattern, pat_index + 1, name, name_index + 1),
        '[' => match_class(pattern, pat_index, character).is_some_and(|(matched, next)| {
            matched && match_component_at(pattern, next, name, name_index + 1)
        }),
        '\\' => {
            pattern
                .get(pat_index + 1)
                .is_some_and(|&escaped| escaped == character)
                && match_component_at(pattern, pat_index + 2, name, name_index + 1)
        }
        _ => token == character && match_component_at(pattern, pat_index + 1, name, name_index + 1),
    }
}

/// Matches a `[...]` character class and returns `(matched, next_index)`.
fn match_class(pattern: &[char], start: usize, character: char) -> Option<(bool, usize)> {
    let mut index = start + 1;
    let negated = pattern.get(index).is_some_and(|ch| matches!(ch, '!' | '^'));
    if negated {
        index += 1;
    }
    let mut matched = false;
    let mut first = true;
    while let Some(&token) = pattern.get(index) {
        if token == ']' && !first {
            return Some((matched != negated, index + 1));
        }
        first = false;
        let (low, next) = class_char(pattern, index)?;
        index = next;
        if pattern.get(index) == Some(&'-')
            && pattern
                .get(index + 1)
                .is_some_and(|&next_ch| next_ch != ']')
        {
            let (high, after) = class_char(pattern, index + 1)?;
            if character >= low && character <= high {
                matched = true;
            }
            index = after;
        } else if character == low {
            matched = true;
        }
    }
    None
}

/// Reads one literal or backslash-escaped character from a class.
fn class_char(pattern: &[char], index: usize) -> Option<(char, usize)> {
    let token = *pattern.get(index)?;
    if token == '\\' {
        return pattern.get(index + 1).map(|&escaped| (escaped, index + 2));
    }
    Some((token, index + 1))
}

#[cfg(test)]
mod tests {
    //! Unit tests for system SSH include glob expansion.

    use cap_std::{ambient_authority, fs_utf8::Dir};
    use tempfile::TempDir;

    use super::expand;

    /// Returns `Ok(())` when `condition` holds, otherwise an error carrying `message`.
    fn ensure(condition: bool, message: impl Into<String>) -> Result<(), String> {
        if condition {
            Ok(())
        } else {
            Err(message.into())
        }
    }

    /// Builds a temporary root with matching and decoy files.
    fn fixture() -> Result<(TempDir, String), String> {
        let temp = TempDir::new().map_err(|error| format!("creating temp tree: {error}"))?;
        let root = temp.path().to_string_lossy().into_owned();
        let dir = Dir::open_ambient_dir(&root, ambient_authority())
            .map_err(|error| format!("opening temp tree: {error}"))?;
        dir.create_dir_all("conf.d")
            .map_err(|error| format!("creating conf.d: {error}"))?;
        dir.write("conf.d/10-alpha.conf", "")
            .map_err(|error| format!("writing fixture: {error}"))?;
        dir.write("conf.d/20-beta.conf", "")
            .map_err(|error| format!("writing fixture: {error}"))?;
        dir.write("conf.d/30-gamma.other", "")
            .map_err(|error| format!("writing fixture: {error}"))?;
        dir.write("conf.d/.hidden.conf", "")
            .map_err(|error| format!("writing fixture: {error}"))?;
        Ok((temp, root))
    }

    #[test]
    fn expands_wildcard_entries_in_sorted_order_and_skips_dotfiles() -> Result<(), String> {
        let (_temp, root) = fixture()?;
        let matches = expand(&format!("{root}/conf.d/*.conf"))
            .map_err(|error| format!("expanding glob: {error}"))?;
        let names: Vec<String> = matches
            .iter()
            .filter_map(|path| path.rsplit('/').next().map(str::to_owned))
            .collect();
        ensure(
            names == vec!["10-alpha.conf", "20-beta.conf"],
            format!("unexpected glob matches: {names:?}"),
        )
    }

    #[test]
    fn a_literal_existing_file_matches_and_a_missing_path_is_empty() -> Result<(), String> {
        let (_temp, root) = fixture()?;
        let literal = format!("{root}/conf.d/10-alpha.conf");
        let matched = expand(&literal).map_err(|error| error.to_string())?;
        ensure(
            matched == vec![literal.clone()],
            format!("literal include matched {matched:?}"),
        )?;
        let missing =
            expand(&format!("{root}/conf.d/missing.conf")).map_err(|error| error.to_string())?;
        ensure(
            missing.is_empty(),
            format!("a missing literal include matched {missing:?}"),
        )
    }

    #[test]
    fn a_missing_directory_yields_no_matches() -> Result<(), String> {
        let (_temp, root) = fixture()?;
        let matches =
            expand(&format!("{root}/absent/*.conf")).map_err(|error| error.to_string())?;
        ensure(
            matches.is_empty(),
            format!("a missing directory matched {matches:?}"),
        )
    }
}
