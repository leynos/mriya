//! Unit tests for the `mriya run` collection and timeout options.
//!
//! These tests parse real command lines with the real Clap parser and build
//! the collection request through the same seam the binary uses, so invalid
//! paths and non-empty destinations are proven to fail before provisioning.

use std::time::Duration;

use mriya::collect::{CollectionPolicy, DEFAULT_COLLECTION_DIGEST_TIMEOUT};
use rstest::rstest;

use super::*;
use crate::cli_args::{build_collection_request, collection_policy};

#[test]
fn collect_requires_collect_to() {
    let error = Cli::try_parse_from(["mriya", "run", "--collect", "results", "--", "echo"])
        .expect_err("--collect without --collect-to must be rejected");

    assert_eq!(
        error.kind(),
        clap::error::ErrorKind::MissingRequiredArgument
    );
    assert!(
        error.to_string().contains("--collect-to"),
        "the diagnostic must name the missing flag: {error}"
    );
}

#[test]
fn repeated_collect_values_are_accepted_in_order() {
    let cli = Cli::try_parse_from([
        "mriya",
        "run",
        "--collect",
        "results",
        "--collect",
        "logs",
        "--collect-to",
        "artefacts",
        "--",
        "echo",
    ])
    .expect("repeated --collect values should parse");
    let Cli::Run(command) = cli else {
        panic!("the arguments should select the run subcommand");
    };

    assert_eq!(
        command.collect,
        vec![String::from("results"), String::from("logs")]
    );
    assert_eq!(command.collect_to.as_deref(), Some("artefacts"));
    assert_eq!(command.command, vec![String::from("echo")]);
}

#[rstest]
#[case::positive_integer("30", Some(30))]
#[case::zero("0", None)]
#[case::negative("-1", None)]
#[case::not_a_number("soon", None)]
fn timeout_must_be_a_positive_integer(#[case] value: &str, #[case] expected: Option<u64>) {
    let flag = format!("--timeout={value}");
    let result = Cli::try_parse_from(["mriya", "run", flag.as_str(), "--", "echo"]);
    if let Some(seconds) = expected {
        let cli = result.expect("a positive timeout should parse");
        let Cli::Run(command) = cli else {
            panic!("the arguments should select the run subcommand");
        };
        assert_eq!(command.timeout, Some(seconds));
    } else {
        let error = result.expect_err("an invalid timeout should be rejected");
        assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
    }
}

#[test]
fn no_collect_to_builds_no_collection_request() {
    let request =
        build_collection_request(&[], None).expect("no collection options configure nothing");

    assert!(
        request.is_none(),
        "no collection options must configure nothing"
    );
}

#[test]
fn collect_without_collect_to_is_rejected_by_the_request_builder() {
    let collect = vec![String::from("results")];

    let error = build_collection_request(&collect, None)
        .expect_err("--collect without --collect-to must fail");

    assert!(
        matches!(error, CliError::InvalidCollection(_)),
        "unexpected error: {error}"
    );
}

#[test]
fn collect_to_alone_builds_an_empty_request_for_the_manifest() {
    let temp = tempfile::TempDir::new().expect("a temporary destination should be created");
    let destination = camino::Utf8PathBuf::from_path_buf(temp.path().join("artefacts"))
        .expect("the destination path should be UTF-8");

    let request = build_collection_request(&[], Some(destination.as_str()))
        .expect("--collect-to alone should prepare a destination")
        .expect("a request is built when --collect-to is set");

    assert!(
        request.paths().is_empty(),
        "an absent --collect must declare no paths"
    );
    assert!(
        request.destination().is_absolute(),
        "the prepared destination must be canonical and absolute"
    );
}

#[rstest]
#[case::absolute("/etc/passwd")]
#[case::parent_traversal("../escape")]
#[case::leading_dash("-flag")]
#[case::reserved_manifest("mriya-manifest.json")]
#[case::reserved_staging(".mriya-collect")]
#[case::backslash("results\\logs")]
fn invalid_collect_paths_are_rejected_before_preparing_the_destination(#[case] raw: &str) {
    let temp = tempfile::TempDir::new().expect("a temporary root should be created");
    let root = camino::Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("UTF-8 path");
    let destination = root.join("artefacts");
    let collect = vec![String::from(raw)];

    let error = build_collection_request(&collect, Some(destination.as_str()))
        .expect_err("an invalid path must be rejected");

    assert!(
        matches!(error, CliError::InvalidCollection(_)),
        "unexpected error: {error}"
    );
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(&root, cap_std::ambient_authority())
        .expect("the temporary root should open");
    assert!(
        dir.metadata("artefacts").is_err(),
        "an invalid path must not prepare the destination"
    );
}

#[test]
fn a_non_empty_collect_destination_is_rejected() {
    let temp = tempfile::TempDir::new().expect("a temporary root should be created");
    let root = camino::Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("UTF-8 path");
    let destination = root.join("artefacts");
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(&root, cap_std::ambient_authority())
        .expect("the temporary root should open");
    dir.create_dir("artefacts")
        .expect("the destination should be created");
    dir.write("artefacts/existing.txt", b"existing")
        .expect("the seed file should be written");
    let collect = vec![String::from("results")];

    let error = build_collection_request(&collect, Some(destination.as_str()))
        .expect_err("a non-empty destination must be rejected");

    assert!(
        matches!(error, CliError::InvalidCollection(_)),
        "unexpected error: {error}"
    );
}

#[test]
fn collect_digest_timeout_overrides_the_collection_policy() {
    let cli = Cli::try_parse_from([
        "mriya",
        "run",
        "--collect",
        "results",
        "--collect-to",
        "artefacts",
        "--collect-digest-timeout",
        "7200",
        "--",
        "echo",
    ])
    .expect("a positive digest timeout should parse");
    let Cli::Run(command) = cli else {
        panic!("the arguments should select the run subcommand");
    };

    assert_eq!(command.collect_digest_timeout, Some(7200));
    let policy = collection_policy(command.collect_digest_timeout);
    assert_eq!(policy.digest_timeout, Duration::from_secs(7200));
}

#[rstest]
#[case::zero("0")]
#[case::negative("-1")]
#[case::not_a_number("soon")]
fn collect_digest_timeout_must_be_a_positive_integer(#[case] value: &str) {
    let flag = format!("--collect-digest-timeout={value}");
    let error = Cli::try_parse_from([
        "mriya",
        "run",
        "--collect-to",
        "artefacts",
        flag.as_str(),
        "--",
        "echo",
    ])
    .expect_err("an invalid digest timeout should be rejected");

    assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
}

#[test]
fn collect_digest_timeout_requires_collect_to() {
    let error = Cli::try_parse_from([
        "mriya",
        "run",
        "--collect-digest-timeout",
        "60",
        "--",
        "echo",
    ])
    .expect_err("--collect-digest-timeout without --collect-to must be rejected");

    assert_eq!(
        error.kind(),
        clap::error::ErrorKind::MissingRequiredArgument
    );
    assert!(
        error.to_string().contains("--collect-to"),
        "the diagnostic must name the missing flag: {error}"
    );
}

#[test]
fn collection_policy_defaults_to_the_standard_digest_timeout() {
    assert_eq!(
        collection_policy(None),
        CollectionPolicy {
            digest_timeout: DEFAULT_COLLECTION_DIGEST_TIMEOUT,
            ..CollectionPolicy::default()
        }
    );
}
