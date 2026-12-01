//! CLI parsing tests for the `mriya compare` subcommand.
//!
//! Kept apart from the run-request tests so each file covers one subcommand.

use clap::Parser as _;

use crate::{
    Cli,
    CliError,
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

#[rstest::rstest]
#[case::duplicate_names(
    vec![OrderedArm::new("same=HEAD"), OrderedArm::new("same=HEAD~1")],
    Vec::new(),
    "compare",
    "must be unique"
)]
#[case::option_like_ref(
    vec![OrderedArm::new("arm=--help")],
    vec![OrderedArm::new("other=.")],
    "--ref",
    "must not begin with '-'"
)]
#[case::one_arm(
    vec![OrderedArm::new("arm=HEAD")],
    Vec::new(),
    "compare",
    "exactly two arms"
)]
#[case::invalid_name(
    vec![OrderedArm::new("bad name=HEAD")],
    vec![OrderedArm::new("other=.")],
    "--ref",
    "only ASCII letters"
)]
fn compare_rejects_invalid_arms(
    #[case] refs: Vec<OrderedArm>,
    #[case] sources: Vec<OrderedArm>,
    #[case] expected_field: &str,
    #[case] expected_reason: &str,
) {
    let err = parse_compare_arms(&refs, &sources).expect_err("the arms must be rejected");

    assert!(
        matches!(
            &err,
            CliError::InvalidOverride { field, message }
                if *field == expected_field && message.contains(expected_reason)
        ),
        "expected {expected_field} mentioning {expected_reason}, got: {err:?}"
    );
}

use proptest::prelude::*;

/// Builds an arm flag carrying an explicit command-line position.
fn arm_at(order: usize, text: &str) -> OrderedArm {
    OrderedArm {
        order,
        text: text.to_owned(),
    }
}

proptest! {
    /// The earlier declaration becomes arm A whatever the value names.
    #[test]
    fn declaration_order_decides_the_first_ref_arm(
        first in 0_usize..100,
        second in 0_usize..100,
    ) {
        prop_assume!(first != second);
        let refs = vec![arm_at(first, "left=HEAD"), arm_at(second, "right=HEAD")];

        let arms = parse_compare_arms(&refs, &[]).expect("two distinct ref arms");

        let expected = if first < second { "left" } else { "right" };
        prop_assert_eq!(arms.first().map(|arm| arm.name.as_str()), Some(expected));
    }

    /// Duplicate names are rejected for every pair of positions.
    #[test]
    fn duplicate_names_are_always_rejected(
        first in 0_usize..100,
        second in 0_usize..100,
    ) {
        prop_assume!(first != second);
        let refs = vec![arm_at(first, "same=HEAD"), arm_at(second, "same=HEAD~1")];

        prop_assert!(parse_compare_arms(&refs, &[]).is_err());
    }

    /// Any non-whitespace character outside the safe alphabet is rejected.
    #[test]
    fn an_unsafe_character_in_a_name_is_rejected(
        prefix in "[A-Za-z0-9_-]{0,5}",
        bad in "[^A-Za-z0-9_=\\s-]",
        suffix in "[A-Za-z0-9_-]{0,5}",
        first in 0_usize..100,
        second in 0_usize..100,
    ) {
        prop_assume!(first != second);
        let name = format!("{prefix}{bad}{suffix}");
        let refs = vec![arm_at(first, &format!("{name}=HEAD")), arm_at(second, "other=HEAD")];

        prop_assert!(parse_compare_arms(&refs, &[]).is_err());
    }
}
