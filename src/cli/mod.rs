//! Command-line interface definitions for the `mriya` binary.
//!
//! This module centralizes the clap parser structures so both the main binary
//! and the build script can reuse them when generating the manual page.

use clap::{ArgMatches, Args, Command, FromArgMatches, Parser, error::Error};

/// One arm flag value together with the position it appeared at.
///
/// The two arm flags are separate clap collections, so clap does not preserve
/// their interleaving. Each value is stamped with the position clap assigned
/// the argument, which restores the declaration order the plan makes
/// meaningful: that order decides which arm is A and which is B.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OrderedArm {
    /// Position of this flag among every argument on the command line.
    pub(crate) order: usize,
    /// The raw `NAME=VALUE` text.
    pub(crate) text: String,
}

impl OrderedArm {
    /// Wraps `text` with an explicit command-line position.
    #[must_use]
    pub(crate) fn at(order: usize, text: impl Into<String>) -> Self {
        Self {
            order,
            text: text.into(),
        }
    }
}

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
    /// Run two sources alternately on one VM for a paired comparison.
    #[command(
        name = "compare",
        about = "Run two sources alternately on one VM for a paired comparison"
    )]
    Compare(CompareCommand),
    /// Prepare a cache volume for this project.
    #[command(name = "init", about = "Prepare a cache volume for this project")]
    Init(InitCommand),
}

/// Instance overrides shared by `run` and `compare`.
#[derive(Debug, Args)]
pub(crate) struct RunOverrides {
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
    /// Override the maximum instance lifetime in minutes (1-1440).
    #[arg(long, value_name = "MINUTES")]
    pub(crate) max_lifetime_minutes: Option<u32>,
}

/// Arguments for the `mriya run` subcommand.
#[derive(Debug, Args)]
pub(crate) struct RunCommand {
    /// Instance overrides shared with `compare`.
    #[command(flatten)]
    pub(crate) overrides: RunOverrides,
    /// Write a machine-readable provenance manifest to this path.
    #[arg(long, value_name = "PATH")]
    pub(crate) manifest: Option<String>,
    /// Command to execute on the remote host (use -- to separate flags).
    #[arg(required = true, trailing_var_arg = true)]
    pub(crate) command: Vec<String>,
}

/// Arguments for the `mriya compare` subcommand.
#[derive(Debug)]
pub(crate) struct CompareCommand {
    /// Instance overrides shared with `run`.
    pub(crate) overrides: RunOverrides,
    /// `--ref` arms in the order the caller declared them.
    pub(crate) refs: Vec<OrderedArm>,
    /// `--source` arms in the order the caller declared them.
    pub(crate) sources: Vec<OrderedArm>,
    /// Repository used to resolve `--ref` arms.
    pub(crate) repo: String,
    /// Number of alternating A/B pairs to run (at least five).
    pub(crate) pairs: u32,
    /// Write the paired-comparison provenance manifest to this path.
    pub(crate) manifest: String,
    /// Command to execute once per arm (use -- to separate flags).
    pub(crate) command: Vec<String>,
}

/// Raw clap surface for `mriya compare`.
///
/// The arm flags stay as strings so [`CompareCommand`] can read the positions
/// clap recorded for each value before the derived parser consumes them. A
/// process-wide counter would leak ordering between parses; clap's own
/// argument positions are local to one parse.
#[derive(Debug, Args)]
struct CompareArgs {
    /// Instance overrides shared with `run`.
    #[command(flatten)]
    overrides: RunOverrides,
    /// Add a Git-ref arm as `NAME=REF`; supply exactly two arms in total.
    ///
    /// The order of `--ref` and `--source` flags together defines arm A and
    /// arm B, so the schedule alternates in the order the caller declared.
    #[arg(long = "ref", value_name = "NAME=REF")]
    refs: Vec<String>,
    /// Add a working-tree arm as `NAME=PATH`; supply exactly two arms in total.
    #[arg(long = "source", value_name = "NAME=PATH")]
    sources: Vec<String>,
    /// Repository used to resolve `--ref` arms.
    #[arg(long, value_name = "PATH", default_value = ".")]
    repo: String,
    /// Number of alternating A/B pairs to run (at least five).
    #[arg(long, value_name = "COUNT", default_value_t = 5)]
    pairs: u32,
    /// Write the paired-comparison provenance manifest to this path.
    #[arg(long, value_name = "PATH")]
    manifest: String,
    /// Command to execute once per arm (use -- to separate flags).
    #[arg(required = true, trailing_var_arg = true)]
    command: Vec<String>,
}

impl FromArgMatches for CompareCommand {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, Error> {
        Self::from_arg_matches_mut(&mut matches.clone())
    }

    /// Parses `matches`, stamping each arm with clap's recorded position.
    fn from_arg_matches_mut(matches: &mut ArgMatches) -> Result<Self, Error> {
        let ref_positions = arm_positions(matches, "refs");
        let source_positions = arm_positions(matches, "sources");
        let parsed = CompareArgs::from_arg_matches_mut(matches)?;
        Ok(Self {
            overrides: parsed.overrides,
            refs: stamp_arm_positions(&ref_positions, parsed.refs),
            sources: stamp_arm_positions(&source_positions, parsed.sources),
            repo: parsed.repo,
            pairs: parsed.pairs,
            manifest: parsed.manifest,
            command: parsed.command,
        })
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }

    fn update_from_arg_matches_mut(&mut self, matches: &mut ArgMatches) -> Result<(), Error> {
        *self = Self::from_arg_matches_mut(matches)?;
        Ok(())
    }
}

impl Args for CompareCommand {
    fn group_id() -> Option<clap::Id> { CompareArgs::group_id() }

    fn augment_args(cmd: Command) -> Command { CompareArgs::augment_args(cmd) }

    fn augment_args_for_update(cmd: Command) -> Command {
        CompareArgs::augment_args_for_update(cmd)
    }
}

/// Collects the positions clap assigned to the values of `id`.
///
/// Called before the derived parser removes those values from `matches`; an
/// absent flag yields an empty list.
fn arm_positions(matches: &ArgMatches, id: &str) -> Vec<usize> {
    matches
        .indices_of(id)
        .map_or_else(Vec::new, Iterator::collect)
}

/// Pairs each parsed arm text with its clap position.
fn stamp_arm_positions(positions: &[usize], texts: Vec<String>) -> Vec<OrderedArm> {
    texts
        .into_iter()
        .enumerate()
        .map(|(index, text)| {
            let order = positions.get(index).copied().unwrap_or(index);
            OrderedArm::at(order, text)
        })
        .collect()
}

/// Arguments for the `mriya init` subcommand.
#[derive(Debug, Args)]
pub(crate) struct InitCommand {
    /// Overwrite an existing cache volume ID in configuration.
    #[arg(long)]
    pub(crate) force: bool,
}

#[cfg(test)]
mod tests {
    //! Parser tests for the handwritten `run` and `init` commands.

    use clap::error::ErrorKind;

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

    /// A run without a remote command is rejected.
    #[test]
    fn run_requires_a_remote_command() {
        let error =
            Cli::try_parse_from(["mriya", "run"]).expect_err("missing command should be rejected");

        assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
    }
}
