//! The `mriya compare` clap surface and its arm-order preservation.
//!
//! The raw arm flags stay as strings so the ordered command can read the
//! positions clap recorded for each value before the derived parser consumes
//! them, restoring the declaration order that decides which arm is A and
//! which is B.

use clap::{ArgMatches, Args, Command, FromArgMatches, error::Error};

use super::RunOverrides;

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
