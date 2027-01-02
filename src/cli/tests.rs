//! Parser tests for the handwritten commands and tag resolutions.

use clap::error::ErrorKind;
use rstest::rstest;

use super::*;

fn parse_run(args: &[&str]) -> RunCommand {
    let cli = Cli::try_parse_from(args).expect("run command should parse");
    let Cli::Run(command) = cli else {
        panic!("expected the run subcommand");
    };
    command
}

/// Remote flags after `--` are the command, never Mriya options.
#[test]
fn run_captures_remote_flags_after_double_dash() {
    let command = parse_run(&["mriya", "run", "--", "--instance-type", "REMOTE"]);

    assert_eq!(command.overrides.instance_type, None);
    assert_eq!(command.command, vec!["--instance-type", "REMOTE"]);
}

/// An override before `--` applies to Mriya; the same spelling after `--`
/// stays in the remote command.
#[test]
fn run_applies_override_before_double_dash_only() {
    let command = parse_run(&[
        "mriya",
        "run",
        "--instance-type",
        "LOCAL",
        "--",
        "--instance-type",
        "REMOTE",
    ]);

    assert_eq!(command.overrides.instance_type.as_deref(), Some("LOCAL"));
    assert_eq!(command.command, vec!["--instance-type", "REMOTE"]);
}

/// `mriya init --force` parses, and an unknown flag is rejected.
#[test]
fn init_accepts_force_and_rejects_unknown_flags() {
    let cli = Cli::try_parse_from(["mriya", "init", "--force"]).expect("init should parse");
    let Cli::Init(command) = cli else {
        panic!("expected the init subcommand");
    };
    assert!(command.force);

    let error = Cli::try_parse_from(["mriya", "init", "--unknown"])
        .expect_err("unknown flag should be rejected");
    assert_eq!(error.kind(), ErrorKind::UnknownArgument);
}

/// `mriya recover --force` parses and sets the force flag.
#[test]
fn recover_accepts_force() {
    let cli =
        Cli::try_parse_from(["mriya", "recover", "--force"]).expect("recover --force should parse");
    let Cli::Recover(command) = cli else {
        panic!("expected the recover subcommand");
    };
    assert!(command.force);
}

/// Recovery without `--force` still parses and refuses ownerless journals.
#[test]
fn recover_defaults_to_refusing_ownerless_journals() {
    let cli = Cli::try_parse_from(["mriya", "recover"]).expect("recover should parse");
    let Cli::Recover(command) = cli else {
        panic!("expected the recover subcommand");
    };
    assert!(!command.force);
}

/// Recovery accepts repeated root and address resolutions as text values.
#[test]
fn recover_accepts_tag_resolutions() {
    let cli = Cli::try_parse_from([
        "mriya",
        "recover",
        "--resolve-unproven-root",
        "mriya-alloc-abc=vol-root",
        "--resolve-unproven-root",
        "mriya-alloc-def=removed",
        "--resolve-unaccounted-address",
        "mriya-alloc-ghi=ip-1",
        "--resolve-unaccounted-address",
        "mriya-alloc-jkl=removed",
    ])
    .expect("recover resolutions should parse");
    let Cli::Recover(command) = cli else {
        panic!("expected the recover subcommand");
    };

    assert_eq!(
        command.resolve_unproven_root,
        vec![
            (
                String::from("mriya-alloc-abc"),
                UnprovenRootResolution::RootId(String::from("vol-root")),
            ),
            (
                String::from("mriya-alloc-def"),
                UnprovenRootResolution::Removed,
            ),
        ]
    );
    assert_eq!(
        command.resolve_unaccounted_address,
        vec![
            (
                String::from("mriya-alloc-ghi"),
                UnaccountedAddressResolution::AddressId(String::from("ip-1")),
            ),
            (
                String::from("mriya-alloc-jkl"),
                UnaccountedAddressResolution::Removed,
            ),
        ]
    );
}

/// A malformed resolution is rejected before the command runs.
#[rstest]
#[case::unproven_missing_separator("--resolve-unproven-root", "mriya-alloc-abc")]
#[case::unproven_missing_tag("--resolve-unproven-root", "=vol-root")]
#[case::unproven_missing_value("--resolve-unproven-root", "mriya-alloc-abc=")]
#[case::unproven_blank_value("--resolve-unproven-root", "mriya-alloc-abc=   ")]
#[case::address_missing_separator("--resolve-unaccounted-address", "mriya-alloc-abc")]
#[case::address_missing_tag("--resolve-unaccounted-address", "=ip-1")]
#[case::address_missing_value("--resolve-unaccounted-address", "mriya-alloc-abc=")]
#[case::address_blank_value("--resolve-unaccounted-address", "mriya-alloc-abc=   ")]
fn recover_rejects_malformed_tag_resolutions(#[case] flag: &str, #[case] value: &str) {
    let error = Cli::try_parse_from(["mriya", "recover", flag, value])
        .expect_err("a malformed resolution must be rejected");

    assert_eq!(error.kind(), ErrorKind::ValueValidation);
}

/// A run without a remote command is rejected.
#[test]
fn run_requires_a_remote_command() {
    let error =
        Cli::try_parse_from(["mriya", "run"]).expect_err("missing command should be rejected");

    assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
}
