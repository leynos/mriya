//! Source-level check for provenance's dependency direction.
//!
//! Provenance is a domain module: it records source identity, digests and the
//! manifest without depending on CLI, provider, janitor or sync adapters. Its
//! test submodules may use the sync adapter to exercise integration, so this
//! guard scans production provenance sources only. An import of one of the
//! forbidden adapter modules fails the test.

use std::io;

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs_utf8::Dir};
use rstest::rstest;

#[path = "provenance_support/scanner.rs"]
mod scanner;

/// The leading path components of the test-only module tree.
const TEST_ONLY: &[&str] = &["src", "provenance", "tests"];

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

/// Returns whether `path` is a member of the test-only provenance tree.
fn is_test_only(path: &Utf8Path) -> bool {
    let mut components = path.components();
    TEST_ONLY
        .iter()
        .all(|expected| components.next().map(|part| part.as_str()) == Some(*expected))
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
        if is_test_only(&path) {
            continue;
        }
        let names = scanner::forbidden_in(&root.read_to_string(&path)?);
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

#[rstest]
#[case::sync_ungrouped("use crate::sync::CommandRunner;", vec!["crate::sync"])]
#[case::sync_grouped("use crate::{sync::CommandRunner};", vec!["crate::sync"])]
#[case::scaleway_ungrouped(
    "use crate::scaleway::Backend;",
    vec!["crate::scaleway"]
)]
#[case::scaleway_grouped("use crate::{scaleway::Backend};", vec!["crate::scaleway"])]
#[case::janitor_ungrouped("use crate::janitor::Janitor;", vec!["crate::janitor"])]
#[case::janitor_grouped("use crate::{janitor::Janitor};", vec!["crate::janitor"])]
#[case::cli_ungrouped("use crate::cli::Cli;", vec!["crate::cli"])]
#[case::cli_grouped("use crate::{cli::Cli};", vec!["crate::cli"])]
#[case::nested_groups(
    "use crate::{scaleway::{Backend, Config}, sync::Syncer};",
    vec!["crate::sync", "crate::scaleway"]
)]
#[case::inline_path("fn run() { let _ = crate::sync::process(); }", vec!["crate::sync"])]
#[case::permitted_crate_import("use crate::provenance::Clock;", vec![])]
#[case::permitted_group("use crate::{provenance::RunIdSource, error::Error};", vec![])]
#[case::line_comment("// use crate::sync::CommandRunner;\n", vec![])]
#[case::block_comment("/* use crate::cli::Cli; */", vec![])]
#[case::string_literal("const TEXT: &str = \"use crate::janitor::Janitor;\";", vec![])]
#[case::raw_string("const TEXT: &str = r#\"crate::scaleway\"#;", vec![])]
fn the_scan_catches_adapter_imports(#[case] source: &str, #[case] expected: Vec<&str>) {
    assert_eq!(scanner::forbidden_in(source), expected);
}

#[test]
fn the_test_only_exemption_requires_the_tests_directory() {
    assert!(is_test_only(Utf8Path::new("src/provenance/tests/mod.rs")));
    assert!(!is_test_only(Utf8Path::new(
        "src/provenance/tests_adapter.rs"
    )));
}
