//! Unit tests for the parse-failure manifest destination scanner.

use std::ffi::OsString;

use mriya::ManifestMode;
use rstest::rstest;

use super::{ManifestDestination, manifest_destination};

/// One command line and the destination the scanner must resolve.
struct ScanCase {
    /// Raw argument vector, including the program name.
    arguments: Vec<&'static str>,
    /// Expected destination, or `None` when no manifest should be written.
    expected: Option<(ManifestMode, &'static str)>,
}

#[rstest]
#[case::run_manifest(ScanCase {
    arguments: vec!["mriya", "run", "--manifest", "run.json"],
    expected: Some((ManifestMode::Run, "run.json")),
})]
#[case::compare_manifest(ScanCase {
    arguments: vec![
        "mriya",
        "compare",
        "--ref",
        "baseline=HEAD~1",
        "--source",
        "candidate=.",
        "--manifest",
        "compare.json",
        "--",
        "echo",
    ],
    expected: Some((ManifestMode::Compare, "compare.json")),
})]
#[case::inline_value(ScanCase {
    arguments: vec![
        "mriya",
        "run",
        "--instance-type=DEV1-M",
        "--manifest=inline.json",
        "cargo",
        "test",
    ],
    expected: Some((ManifestMode::Run, "inline.json")),
})]
#[case::after_separator(ScanCase {
    arguments: vec!["mriya", "run", "--", "echo", "--manifest", "remote.json"],
    expected: None,
})]
#[case::after_positional_command(ScanCase {
    arguments: vec!["mriya", "run", "cargo", "test", "--manifest", "remote.json"],
    expected: None,
})]
#[case::last_value_wins(ScanCase {
    arguments: vec![
        "mriya",
        "run",
        "--manifest",
        "first.json",
        "--manifest",
        "second.json",
    ],
    expected: Some((ManifestMode::Run, "second.json")),
})]
#[case::blank_value(ScanCase {
    arguments: vec!["mriya", "run", "--manifest=  "],
    expected: None,
})]
#[case::option_like_value(ScanCase {
    arguments: vec!["mriya", "compare", "--manifest", "--ref", "a=HEAD"],
    expected: None,
})]
#[case::unknown_subcommand(ScanCase {
    arguments: vec!["mriya", "init", "--manifest", "out.json"],
    expected: None,
})]
#[case::option_like_before_later_manifest(ScanCase {
    arguments: vec![
        "mriya",
        "run",
        "--manifest",
        "--instance-type",
        "DEV1-M",
        "--manifest",
        "out.json",
    ],
    expected: Some((ManifestMode::Run, "out.json")),
})]
#[case::other_option_value_skipped(ScanCase {
    arguments: vec![
        "mriya",
        "compare",
        "--ref",
        "baseline=HEAD~1",
        "--instance-type",
        "DEV1-M",
        "--source",
        "candidate=.",
        "--manifest",
        "out.json",
    ],
    expected: Some((ManifestMode::Compare, "out.json")),
})]
fn manifest_destination_scans_the_command_line(#[case] case: ScanCase) {
    let arguments: Vec<OsString> = case.arguments.into_iter().map(OsString::from).collect();
    let expected = case.expected.map(|(mode, path)| ManifestDestination {
        mode,
        path: String::from(path),
    });

    assert_eq!(manifest_destination(&arguments), expected);
}
