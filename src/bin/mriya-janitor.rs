//! Scaleway resource janitor for Mriya.
//!
//! In its default mode this binary deletes any Scaleway resources tagged with
//! `mriya-test-run-<MRIYA_TEST_RUN_ID>` and then verifies the set is empty. With
//! `--expired` it instead sweeps instances whose `mriya-expires-<seconds>` tag
//! has passed, which is the backstop for a local process that died before it
//! could tear its instance down.

use std::io::Write as _;

use clap::Parser;
use mriya::janitor::{DEFAULT_SCW_BIN, Janitor, JanitorConfig, TEST_RUN_ID_ENV};

/// Command-line arguments for the janitor.
#[derive(Debug, Parser)]
#[command(
    name = "mriya-janitor",
    about = "Delete Scaleway test resources or expired Mriya instances"
)]
struct Cli {
    /// Scaleway project id used to scope discovery.
    #[arg(long, env = "SCW_DEFAULT_PROJECT_ID")]
    project_id: String,
    /// Test run id used to compute the tag (`mriya-test-run-<id>`).
    ///
    /// Required in the default mode and ignored with `--expired`.
    #[arg(long, env = TEST_RUN_ID_ENV, required_unless_present = "expired")]
    test_run_id: Option<String>,
    /// Path to the Scaleway CLI binary.
    #[arg(long, default_value = DEFAULT_SCW_BIN)]
    scw_bin: String,
    /// Sweep instances whose expiry tag has passed.
    #[arg(long)]
    expired: bool,
    /// Report what an expired sweep would delete, without deleting anything.
    #[arg(long, requires = "expired")]
    dry_run: bool,
}

fn main() -> Result<(), String> {
    let cli = Cli::parse();
    let config = if cli.expired {
        JanitorConfig::expired(cli.project_id, cli.scw_bin).map_err(|err| err.to_string())?
    } else {
        let test_run_id = cli
            .test_run_id
            .ok_or_else(|| String::from("--test-run-id is required unless --expired is set"))?;
        JanitorConfig::new(cli.project_id, test_run_id, cli.scw_bin)
            .map_err(|err| err.to_string())?
    };
    let janitor = Janitor::with_process_runner(config.with_dry_run(cli.dry_run));
    let summary = janitor.sweep().map_err(|err| err.to_string())?;
    writeln!(
        std::io::stdout(),
        concat!(
            "janitor sweep complete: matched_servers={}, deleted_servers={}, ",
            "deleted_volumes={}, skipped_servers={}, dry_run={}"
        ),
        summary.matched_servers,
        summary.deleted_servers,
        summary.deleted_volumes,
        summary.skipped_servers,
        summary.dry_run
    )
    .map_err(|err| err.to_string())?;
    Ok(())
}
