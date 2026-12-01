//! CLI parsing tests for the `mriya compare` subcommand.
//!
//! Kept apart from the run-request tests so each file covers one subcommand.

use clap::Parser as _;

use crate::{
    Cli,
    cli::OrderedArm,
    cli_args::{CompareArmSource, parse_compare_arms, validate_compare_pairs},
};

/// The first arm flag declared is arm A, even when it is a `--source`.
///
/// The schedule alternates A/B, B/A, ..., so the declaration order decides
/// which arm takes the extra first position in an odd number of pairs.
#[test]
fn compare_keeps_the_declared_arm_order_across_flag_families() {
    let cli = Cli::try_parse_from([
        "mriya",
        "compare",
        "--source",
        "candidate=.",
        "--ref",
        "baseline=HEAD",
        "--manifest",
        "out.json",
        "--",
        "echo",
        "ok",
    ])
    .expect("the compare arguments should parse");
    let Cli::Compare(command) = cli else {
        panic!("the arguments should select the compare subcommand");
    };

    let arms =
        parse_compare_arms(&command.refs, &command.sources).expect("the two arms should be valid");
    assert_eq!(arms.first().map(|arm| arm.name.as_str()), Some("candidate"));
    assert!(matches!(
        arms.first().map(|arm| &arm.source),
        Some(CompareArmSource::WorkingTree(path)) if path.as_str() == "."
    ));
    assert_eq!(arms.get(1).map(|arm| arm.name.as_str()), Some("baseline"));
    assert!(matches!(
        arms.get(1).map(|arm| &arm.source),
        Some(CompareArmSource::Ref(reference)) if reference == "HEAD"
    ));
}

#[test]
fn compare_parses_two_arms_and_defaults_to_five_pairs() {
    let cli = Cli::try_parse_from([
        "mriya",
        "compare",
        "--ref",
        "baseline=HEAD",
        "--source",
        "candidate=.",
        "--manifest",
        "out.json",
        "--",
        "echo",
        "ok",
    ])
    .expect("the compare arguments should parse");
    let Cli::Compare(command) = cli else {
        panic!("the arguments should select the compare subcommand");
    };

    assert_eq!(command.pairs, 5);
    assert_eq!(command.manifest, "out.json");
    assert_eq!(
        command.command,
        vec![String::from("echo"), String::from("ok")]
    );
    let arms =
        parse_compare_arms(&command.refs, &command.sources).expect("the two arms should be valid");
    assert_eq!(arms.len(), 2);
    assert_eq!(arms.first().map(|arm| arm.name.as_str()), Some("baseline"));
    assert!(matches!(
        arms.first().map(|arm| &arm.source),
        Some(CompareArmSource::Ref(reference)) if reference == "HEAD"
    ));
    assert_eq!(arms.get(1).map(|arm| arm.name.as_str()), Some("candidate"));
    assert!(matches!(
        arms.get(1).map(|arm| &arm.source),
        Some(CompareArmSource::WorkingTree(path)) if path.as_str() == "."
    ));
}

#[test]
fn compare_requires_a_manifest_path() {
    let result = Cli::try_parse_from([
        "mriya", "compare", "--ref", "a=HEAD", "--ref", "b=HEAD~1", "--", "echo",
    ]);

    let err = result.expect_err("the manifest path is mandatory");
    assert!(
        err.to_string().contains("--manifest"),
        "the error should name the missing manifest: {err}"
    );
    let with_manifest = Cli::try_parse_from([
        "mriya",
        "compare",
        "--ref",
        "a=HEAD",
        "--ref",
        "b=HEAD~1",
        "--manifest",
        "out.json",
        "--",
        "echo",
    ]);
    assert!(
        with_manifest.is_ok(),
        "the same arguments with --manifest should parse"
    );
}

#[test]
fn compare_rejects_fewer_than_five_pairs() {
    assert!(validate_compare_pairs(4).is_err());
    assert_eq!(validate_compare_pairs(5).ok(), Some(5));
    assert_eq!(validate_compare_pairs(7).ok(), Some(7));
}

#[test]
fn compare_rejects_duplicate_and_option_like_arms() {
    assert!(
        parse_compare_arms(
            &[OrderedArm::new("same=HEAD"), OrderedArm::new("same=HEAD~1")],
            &[],
        )
        .is_err()
    );
    assert!(
        parse_compare_arms(
            &[OrderedArm::new("arm=--help")],
            &[OrderedArm::new("other=.")]
        )
        .is_err()
    );
    assert!(
        parse_compare_arms(&[OrderedArm::new("arm=HEAD")], &[]).is_err(),
        "exactly two arms are required"
    );
    assert!(
        parse_compare_arms(
            &[OrderedArm::new("bad name=HEAD")],
            &[OrderedArm::new("other=.")]
        )
        .is_err()
    );
}
