//! Command-line interface definitions for the `mriya` binary.
//!
//! This module centralizes the clap parser structures so both the main binary
//! and the build script can reuse them when generating the manual page.

use clap::Parser;

/// Top-level CLI for the `mriya` binary.
#[derive(Debug, Parser)]
#[command(
    name = "mriya",
    about = "Teleport your workspace to a Scaleway VM and run commands remotely",
    arg_required_else_help = true
)]
pub(crate) enum Cli {
    /// Provision, sync, and run a command over SSH.
    #[command(name = "run", about = "Provision, sync, and run a command over SSH")]
    Run(RunCommand),
    /// Prepare a cache volume for this project.
    #[command(name = "init", about = "Prepare a cache volume for this project")]
    Init(InitCommand),
    /// Clean up resources recorded by an interrupted run or init.
    #[command(
        name = "recover",
        about = "Clean up resources recorded by an interrupted run or init"
    )]
    Recover(RecoverCommand),
}

/// Arguments for the `mriya run` subcommand.
#[derive(Debug, Parser)]
pub(crate) struct RunCommand {
    /// Override the Scaleway instance type (commercial type) for this run.
    ///
    /// The Scaleway backend validates availability in the selected zone during
    /// provisioning, and rejects unknown values with a provider-specific
    /// error.
    #[arg(long, value_name = "TYPE")]
    pub(crate) instance_type: Option<String>,
    /// Override the image label for this run.
    ///
    /// The Scaleway backend resolves the label to a concrete image identifier
    /// for the selected architecture and zone, and rejects unknown labels with
    /// a provider-specific error.
    #[arg(long, value_name = "IMAGE")]
    pub(crate) image: Option<String>,
    /// Provide cloud-init user-data inline for this run (cloud-config YAML or script).
    ///
    /// This payload is passed through to the backend and applied during the
    /// instance's first boot before the remote command is executed.
    #[arg(long, value_name = "USER_DATA", conflicts_with = "cloud_init_file")]
    pub(crate) cloud_init: Option<String>,
    /// Provide cloud-init user-data from a local file for this run.
    #[arg(long, value_name = "PATH", conflicts_with = "cloud_init")]
    pub(crate) cloud_init_file: Option<String>,
    /// Copy each declared remote path into `--collect-to` before teardown.
    ///
    /// Repeat the flag once per path. Paths are relative to the remote
    /// workspace and validated before provisioning; a trailing slash and a
    /// leading `./` are normalized away.
    #[arg(
        long = "collect",
        value_name = "PATH",
        action = clap::ArgAction::Append,
        requires = "collect_to"
    )]
    pub(crate) collect: Vec<String>,
    /// Local directory that receives collected files and the run manifest.
    ///
    /// The directory is created when absent and must be empty when present.
    /// Used without `--collect`, it writes only the manifest.
    #[arg(long = "collect-to", value_name = "DIR")]
    pub(crate) collect_to: Option<String>,
    /// Stop the remote command after this many seconds.
    ///
    /// The command runs under `timeout --kill-after=30s <N>s`, so an
    /// overrunning workload exits 124 and one that ignores `SIGTERM` exits 137
    /// after the grace period. Collection still runs afterwards.
    #[arg(
        long = "timeout",
        value_name = "SECONDS",
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    pub(crate) timeout: Option<u64>,
    /// Command to execute on the remote host (use -- to separate flags).
    #[arg(required = true, trailing_var_arg = true)]
    pub(crate) command: Vec<String>,
}

/// Arguments for the `mriya init` subcommand.
#[derive(Debug, Parser)]
pub(crate) struct InitCommand {
    /// Overwrite an existing cache volume ID in configuration.
    #[arg(long)]
    pub(crate) force: bool,
}

/// Arguments for the `mriya recover` subcommand.
///
/// Recovery needs no journal argument: it replays every journal in the state
/// directory, so an operator never has to know which allocation was
/// interrupted.
#[derive(Debug, Parser)]
pub(crate) struct RecoverCommand {
    /// Replay journals whose owning process could not be identified.
    ///
    /// A journal records no owner on a host where `/proc` is unavailable, so
    /// recovery cannot tell an interrupted run from a live one. Such a journal
    /// is kept unless this flag asserts that no run owns it.
    #[arg(long)]
    pub(crate) force: bool,
    /// Explicitly resolve a journal whose create-time root is unproven.
    ///
    /// Repeat for several journals. `TAG=VOLUME_ID` records an
    /// operator-verified root volume identifier; `TAG=removed` clears the
    /// marker after the operator confirms the unproven root and its server
    /// were removed. Without either, recovery leaves the server retained.
    #[arg(
        long = "resolve-unproven-root",
        value_name = "TAG=VALUE",
        value_parser = parse_unproven_root_resolution
    )]
    pub(crate) resolve_unproven_root: Vec<(String, UnprovenRootResolution)>,
    /// Explicitly resolve a journal whose create response reported a public
    /// address that could not be accounted for.
    ///
    /// `TAG=IP_ID` records an operator-verified owned dynamic public address;
    /// repeat it once per unaccounted address for the same tag, or for several
    /// journals. It cannot resolve a journal whose number of unaccounted
    /// addresses is unknown. `TAG=removed` clears every unaccounted address for
    /// that tag after the operator confirms they and their server were removed;
    /// it cannot be combined with an identifier for the same tag or repeated.
    /// Without a resolution, recovery leaves the server retained.
    #[arg(
        long = "resolve-unaccounted-address",
        value_name = "TAG=IP_ID|TAG=removed",
        value_parser = parse_unaccounted_address_resolution
    )]
    pub(crate) resolve_unaccounted_address: Vec<(String, UnaccountedAddressResolution)>,
}

/// Splits `TAG=VALUE` and validates both halves.
///
/// The tag stays text here because this module is also compiled into the
/// build script that renders the man page, which cannot depend on the crate.
/// The command entry point validates it as an allocation tag before any
/// journal is opened.
fn parse_tagged_value(
    argument: &str,
    expected: &str,
    value_label: &str,
) -> Result<(String, String), String> {
    let Some((tag_text, raw_value)) = argument.split_once('=') else {
        return Err(format!(
            "expected {expected} or TAG=removed, got {argument}"
        ));
    };
    let tag = tag_text.trim();
    if tag.is_empty() {
        return Err(String::from(
            "the resolution must name an allocation tag before `=`",
        ));
    }
    let value = raw_value.trim();
    if value.is_empty() {
        return Err(format!(
            "the resolution for {tag} must name a {value_label} or `removed`"
        ));
    }
    Ok((tag.to_owned(), value.to_owned()))
}

/// Explicit operator resolution for one unproven-root journal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum UnprovenRootResolution {
    /// Root volume identifier the operator verified as the create-time root.
    RootId(String),
    /// The operator confirmed the unproven root and its server were removed.
    Removed,
}

impl UnprovenRootResolution {
    /// Parses `TAG=VOLUME_ID` or `TAG=removed`.
    ///
    /// The tag stays text here because this module is also compiled into the
    /// build script that renders the man page, which cannot depend on the
    /// crate. The command entry point validates it as an allocation tag before
    /// any journal is opened.
    fn parse(argument: &str) -> Result<(String, Self), String> {
        let (tag, value) = parse_tagged_value(argument, "TAG=VOLUME_ID", "volume identifier")?;
        let resolution = if value == "removed" {
            Self::Removed
        } else {
            Self::RootId(value)
        };
        Ok((tag, resolution))
    }
}

/// Clap value parser for `--resolve-unproven-root`.
fn parse_unproven_root_resolution(
    argument: &str,
) -> Result<(String, UnprovenRootResolution), String> {
    UnprovenRootResolution::parse(argument)
}

/// Explicit operator resolution for one unaccounted-public-address journal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum UnaccountedAddressResolution {
    /// Owned dynamic public address identifier the operator verified.
    AddressId(String),
    /// The operator confirmed the unaccounted addresses and server were
    /// removed.
    Removed,
}

impl UnaccountedAddressResolution {
    /// Parses `TAG=IP_ID` or `TAG=removed`.
    ///
    /// The tag stays text here because this module is also compiled into the
    /// build script that renders the man page, which cannot depend on the
    /// crate. The command entry point validates it as an allocation tag before
    /// any journal is opened.
    fn parse(argument: &str) -> Result<(String, Self), String> {
        let (tag, value) = parse_tagged_value(argument, "TAG=IP_ID", "public IP identifier")?;
        let resolution = if value == "removed" {
            Self::Removed
        } else {
            Self::AddressId(value)
        };
        Ok((tag, resolution))
    }
}

/// Clap value parser for `--resolve-unaccounted-address`.
fn parse_unaccounted_address_resolution(
    argument: &str,
) -> Result<(String, UnaccountedAddressResolution), String> {
    UnaccountedAddressResolution::parse(argument)
}

#[cfg(test)]
mod tests {
    //! Parser tests for the handwritten `run` and `init` commands.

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

        assert_eq!(command.instance_type, None);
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

        assert_eq!(command.instance_type.as_deref(), Some("LOCAL"));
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
        let cli = Cli::try_parse_from(["mriya", "recover", "--force"])
            .expect("recover --force should parse");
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
}
