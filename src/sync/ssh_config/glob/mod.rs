//! Filesystem globbing for system SSH configuration includes.
//!
//! OpenSSH expands each `Include` argument with `glob(3)`. System
//! configurations refer to configuration directories such as
//! `/etc/ssh/ssh_config.d/*.conf`, so the rewriter must expand the same
//! simple path patterns to discover the files it needs to copy. Directory
//! entries are visited in sorted order and a wildcard does not match a
//! leading dot, matching the default `glob(3)` behaviour.

use std::io;

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};

mod class;
mod matcher;
mod pattern;

use matcher::EntryFilter;
use pattern::{Component, GlobPattern};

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
    let parsed = GlobPattern::parse(pattern);
    if !parsed.has_wildcard() {
        return Ok(literal_match(&parsed));
    }
    let mut matches = Vec::new();
    expand_at(&parsed.root(), parsed.components(), &mut matches)?;
    Ok(matches)
}

/// Checks a literal include path with no unescaped wildcards.
///
/// Escapes are removed before the path is opened, so `foo\?.conf` names the
/// file `foo?.conf`; the returned match is the real filesystem path.
fn literal_match(parsed: &GlobPattern) -> Vec<String> {
    let mut unescaped_root = String::new();
    for (index, component) in parsed.components().iter().enumerate() {
        if index == 0 {
            unescaped_root.push_str(parsed.root().as_str());
        } else {
            unescaped_root.push('/');
        }
        unescaped_root.push_str(&component.unescaped());
    }
    if is_file(Utf8Path::new(&unescaped_root)) {
        vec![unescaped_root]
    } else {
        Vec::new()
    }
}

/// Returns whether `path` opens as a regular file (or a symlink to one).
fn is_file(path: &Utf8Path) -> bool {
    cap_std::fs_utf8::File::open_ambient(path, ambient_authority())
        .and_then(|file| file.metadata())
        .is_ok_and(|metadata| metadata.is_file())
}

/// Recursively expands remaining path `components` beneath `current`.
fn expand_at(
    current: &Utf8Path,
    components: &[Component],
    matches: &mut Vec<String>,
) -> io::Result<()> {
    let Some((component, remaining)) = components.split_first() else {
        record_match(current, matches);
        return Ok(());
    };
    if !component.has_meta() {
        return expand_at(&current.join(component.unescaped()), remaining, matches);
    }
    expand_wildcard_at(current, component, remaining, matches)
}

/// Records `current` when a complete literal path names a readable file.
fn record_match(current: &Utf8Path, matches: &mut Vec<String>) {
    if is_file(current) {
        matches.push(current.as_str().to_owned());
    }
}

/// Expands one wildcard `component` beneath `current`, recursing into each
/// matching directory entry in sorted order.
fn expand_wildcard_at(
    current: &Utf8Path,
    component: &Component,
    remaining: &[Component],
    matches: &mut Vec<String>,
) -> io::Result<()> {
    let Some(names) = sorted_entries(current)? else {
        return Ok(());
    };
    let filter = EntryFilter::new(component);
    for name in names {
        if filter.accepts(&name) {
            expand_at(&current.join(&name), remaining, matches)?;
        }
    }
    Ok(())
}

/// Returns sorted entry names of `current`, or `None` when it is absent.
fn sorted_entries(current: &Utf8Path) -> io::Result<Option<Vec<String>>> {
    let entries = match Dir::open_ambient_dir(current, ambient_authority()) {
        Ok(dir) => dir,
        Err(error) if is_missing(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut names = Vec::new();
    for entry_result in entries.entries()? {
        names.push(entry_result?.file_name()?);
    }
    names.sort();
    Ok(Some(names))
}

/// Returns whether an ambient open failure means the path is absent.
fn is_missing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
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
