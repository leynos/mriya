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

/// Returns the module path of a provenance source file, excluding the crate
/// root.
///
/// For example, `src/provenance/mod.rs` is `["provenance"]` and
/// `src/provenance/child/mod.rs` is `["provenance", "child"]`.
fn module_path(path: &Utf8Path) -> Vec<String> {
    let mut segments = path
        .components()
        .map(|component| component.as_str().to_owned())
        .collect::<Vec<_>>();
    // Drop the `src` directory and the file name.
    segments.remove(0);
    let file = segments.pop().unwrap_or_default();
    if file != "mod.rs"
        && let Some(stem) = file.strip_suffix(".rs")
    {
        segments.push(stem.to_owned());
    }
    segments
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
        let module = module_path(&path);
        let module_refs = module.iter().map(String::as_str).collect::<Vec<_>>();
        let names = scanner::forbidden_in(&root.read_to_string(&path)?, &module_refs);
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
#[case::raw_sync_ungrouped("use crate::r#sync::CommandRunner;", vec!["crate::sync"])]
#[case::raw_sync_grouped("use crate::{r#sync::CommandRunner};", vec!["crate::sync"])]
#[case::raw_scaleway_ungrouped(
    "use crate::r#scaleway::Backend;",
    vec!["crate::scaleway"]
)]
#[case::raw_scaleway_grouped(
    "use crate::{r#scaleway::Backend};",
    vec!["crate::scaleway"]
)]
#[case::raw_janitor_ungrouped("use crate::r#janitor::Janitor;", vec!["crate::janitor"])]
#[case::raw_janitor_grouped("use crate::{r#janitor::Janitor};", vec!["crate::janitor"])]
#[case::raw_cli_ungrouped("use crate::r#cli::Cli;", vec!["crate::cli"])]
#[case::raw_cli_grouped("use crate::{r#cli::Cli};", vec!["crate::cli"])]
#[case::root_super_sync("use super::sync::CommandRunner;", vec!["crate::sync"])]
#[case::root_super_grouped("use super::{sync::CommandRunner};", vec!["crate::sync"])]
#[case::root_super_scaleway("use super::scaleway::Backend;", vec!["crate::scaleway"])]
#[case::root_super_janitor("use super::janitor::Janitor;", vec!["crate::janitor"])]
#[case::root_super_cli("use super::cli::Cli;", vec!["crate::cli"])]
#[case::root_permitted_super("use super::provenance::Clock;", vec![])]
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
    assert_eq!(scanner::forbidden_in(source, &["provenance"]), expected);
}

#[rstest]
#[case::child_super_one_level("use super::sync::CommandRunner;", vec![])]
#[case::child_super_two_levels(
    "use super::super::sync::CommandRunner;",
    vec!["crate::sync"]
)]
#[case::child_super_two_levels_scaleway(
    "use super::super::r#scaleway::Backend;",
    vec!["crate::scaleway"]
)]
#[case::child_permitted_same_module("use super::helper::Thing;", vec![])]
#[case::child_inline_ancestor(
    "fn run() { let _ = super::super::janitor::process(); }",
    vec!["crate::janitor"]
)]
fn the_scan_resolves_ancestor_paths_in_a_child_module(
    #[case] source: &str,
    #[case] expected: Vec<&str>,
) {
    // A child module `provenance::child` reaches the crate root with two
    // `super` segments; one `super` reaches `provenance` itself.
    assert_eq!(
        scanner::forbidden_in(source, &["provenance", "child"]),
        expected
    );
}

#[rstest]
#[case::inline_child_super(
    "mod child { use super::super::sync::CommandRunner; }",
    vec!["crate::sync"]
)]
#[case::inline_child_grouped(
    "mod child { use super::super::{sync::CommandRunner}; }",
    vec!["crate::sync"]
)]
#[case::inline_child_inline_path(
    "mod child { fn run() { let _ = super::super::janitor::process(); } }",
    vec!["crate::janitor"]
)]
#[case::inline_nested_child(
    "mod outer { mod inner { use super::super::super::scaleway::Backend; } }",
    vec!["crate::scaleway"]
)]
#[case::inline_child_permitted_ancestor(
    "mod child { use super::super::provenance::Clock; }",
    vec![]
)]
#[case::inline_child_permitted_peer("mod child { use super::helper::Thing; }", vec![])]
#[case::inline_child_crate_path(
    "mod child { use crate::cli::Cli; }",
    vec!["crate::cli"]
)]
fn the_scan_resolves_ancestor_paths_in_an_inline_module(
    #[case] source: &str,
    #[case] expected: Vec<&str>,
) {
    // An inline `mod child { ... }` adds one segment below the file's own
    // module, so its `super::super` reaches the crate root.
    assert_eq!(scanner::forbidden_in(source, &["provenance"]), expected);
}

#[test]
fn the_test_only_exemption_requires_the_tests_directory() {
    assert!(is_test_only(Utf8Path::new("src/provenance/tests/mod.rs")));
    assert!(!is_test_only(Utf8Path::new(
        "src/provenance/tests_adapter.rs"
    )));
}
