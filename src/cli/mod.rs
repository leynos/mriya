//! Command-line interface definitions for the `mriya` binary.
//!
//! This module centralizes the clap parser structures so both the main binary
//! and the build script can reuse them when generating the manual page.

use clap::{Args, Parser};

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
#[derive(Debug, Args)]
pub(crate) struct CompareCommand {
    /// Instance overrides shared with `run`.
    #[command(flatten)]
    pub(crate) overrides: RunOverrides,
    /// Add a Git-ref arm as `NAME=REF`; supply exactly two arms in total.
    #[arg(long = "ref", value_name = "NAME=REF")]
    pub(crate) refs: Vec<String>,
    /// Add a working-tree arm as `NAME=PATH`; supply exactly two arms in total.
    #[arg(long = "source", value_name = "NAME=PATH")]
    pub(crate) sources: Vec<String>,
    /// Repository used to resolve `--ref` arms.
    #[arg(long, value_name = "PATH", default_value = ".")]
    pub(crate) repo: String,
    /// Number of alternating A/B pairs to run (at least five).
    #[arg(long, value_name = "COUNT", default_value_t = 5)]
    pub(crate) pairs: u32,
    /// Write the paired-comparison provenance manifest to this path.
    #[arg(long, value_name = "PATH")]
    pub(crate) manifest: String,
    /// Command to execute once per arm (use -- to separate flags).
    #[arg(required = true, trailing_var_arg = true)]
    pub(crate) command: Vec<String>,
}

/// Arguments for the `mriya init` subcommand.
#[derive(Debug, Args)]
pub(crate) struct InitCommand {
    /// Overwrite an existing cache volume ID in configuration.
    #[arg(long)]
    pub(crate) force: bool,
}
