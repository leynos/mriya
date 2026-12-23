//! Source-level check for provenance's dependency direction.
//!
//! Provenance is a domain module: it records source identity, digests and the
//! manifest without depending on CLI, provider, janitor or sync adapters. Its
//! test submodules may use the sync adapter to exercise integration, so this
//! guard scans production provenance sources only. A direct import of one of
//! the forbidden adapter modules fails the test.

use std::io;

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs_utf8::Dir};

/// Module paths provenance must not name in production source.
const FORBIDDEN: &[&str] = &[
    "crate::sync",
    "crate::scaleway",
    "crate::janitor",
    "crate::cli",
];

/// Files whose test-only imports exercise adapter integration.
const TEST_ONLY: &[&str] = &["src/provenance/tests"];

/// Collects every `.rs` file under `dir`, relative to the package root.
fn rust_files(dir: &Dir, prefix: &Utf8Path, found: &mut Vec<Utf8PathBuf>) -> io::Result<()> {
    for listed in dir.entries()? {
        let entry = listed?;
        let name = entry.file_name()?;
        let path = prefix.join(&name);
        if entry.file_type()?.is_dir() {
            rust_files(&dir.open_dir(&name)?, &path, found)?;
        } else if path.extension() == Some("rs") {
            found.push(path);
        }
    }
    Ok(())
}

/// Returns the forbidden names `source` contains.
fn forbidden_in(source: &str) -> Vec<&'static str> {
    FORBIDDEN
        .iter()
        .copied()
        .filter(|name| source.contains(name))
        .collect()
}

/// Lists production provenance files that name a forbidden adapter module.
fn violations(root: &Dir) -> io::Result<Vec<String>> {
    let mut files = Vec::new();
    rust_files(
        &root.open_dir("src/provenance")?,
        Utf8Path::new("src/provenance"),
        &mut files,
    )?;
    let mut found = Vec::new();
    for path in files {
        let path_text = path.as_str();
        if TEST_ONLY.iter().any(|prefix| path_text.starts_with(prefix)) {
            continue;
        }
        let names = forbidden_in(&root.read_to_string(&path)?);
        if !names.is_empty() {
            found.push(format!("{path}: {names:?}"));
        }
    }
    Ok(found)
}

/// Opens the package root, the directory holding `src/` and `Cargo.toml`.
fn package_root() -> io::Result<Dir> {
    Dir::open_ambient_dir(env!("CARGO_MANIFEST_DIR"), ambient_authority())
}

#[test]
fn provenance_does_not_depend_on_adapter_modules() {
    let root = package_root().expect("the package root should open");
    let found = violations(&root).expect("the source tree should be readable");

    assert!(
        found.is_empty(),
        "provenance production sources must not import adapter modules: {found:#?}"
    );
}

#[test]
fn the_scan_catches_a_direct_adapter_import() {
    assert_eq!(
        forbidden_in("use crate::sync::CommandRunner;"),
        vec!["crate::sync"]
    );
}
