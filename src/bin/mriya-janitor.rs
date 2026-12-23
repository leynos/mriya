//! Scaleway resource janitor for Mriya.
//!
//! In its default mode this binary deletes any Scaleway resources tagged with
//! `mriya-test-run-<MRIYA_TEST_RUN_ID>` and then verifies the set is empty. With
//! `--expired` it instead sweeps instances whose `mriya-expires-<seconds>` tag
//! has passed, which is the backstop for a local process that died before it
//! could tear its instance down.

use std::io::Write as _;

use clap::Parser;
use mriya::{
    janitor::{DEFAULT_SCW_BIN, Janitor, JanitorConfig, TEST_RUN_ID_ENV},
    provenance::SYSTEM_CLOCK,
};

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
    let janitor =
        Janitor::with_process_runner(config.with_dry_run(cli.dry_run)).with_clock(&SYSTEM_CLOCK);
    let summary = janitor.sweep().map_err(|err| err.to_string())?;
    writeln!(std::io::stdout(), "{}", format_summary(&summary)).map_err(|err| err.to_string())?;
    Ok(())
}

/// Renders one sweep summary as the CLI's single output line.
fn format_summary(summary: &mriya::janitor::SweepSummary) -> String {
    format!(
        concat!(
            "janitor sweep complete: matched_servers={}, deleted_servers={}, ",
            "matched_volumes={}, deleted_volumes={}, skipped_servers={}, dry_run={}"
        ),
        summary.matched_servers,
        summary.deleted_servers,
        summary.matched_volumes,
        summary.deleted_volumes,
        summary.skipped_servers,
        summary.dry_run
    )
}

#[cfg(test)]
mod tests {
    //! CLI output formatting.

    use mriya::janitor::SweepSummary;

    use super::format_summary;

    #[test]
    fn the_summary_reports_matched_and_deleted_volumes() {
        let summary = SweepSummary {
            matched_servers: 2,
            deleted_servers: 2,
            matched_volumes: 3,
            deleted_volumes: 2,
            skipped_servers: 0,
            dry_run: true,
        };

        let line = format_summary(&summary);

        assert!(line.contains("matched_volumes=3"), "{line}");
        assert!(line.contains("deleted_volumes=2"), "{line}");
        assert!(line.contains("dry_run=true"), "{line}");
    }
}

#[cfg(test)]
mod cli_tests {
    //! Command-line parsing rules.

    use std::ffi::OsStr;

    use clap::{CommandFactory as _, FromArgMatches as _};
    use mriya::janitor::TEST_RUN_ID_ENV;

    use super::Cli;

    /// Parses arguments with the test-run-id environment binding removed.
    ///
    /// Clap applies `env = TEST_RUN_ID_ENV` even to `try_parse_from`, so a
    /// shell that exports the variable would otherwise change what these
    /// tests assert. The production binding is checked separately below.
    fn parse_without_env(args: &[&str]) -> Result<Cli, clap::Error> {
        let mut command = Cli::command().mut_arg("test_run_id", |arg| arg.env(None::<&str>));
        let matches = command.try_get_matches_from_mut(args)?;
        Cli::from_arg_matches(&matches)
    }

    #[test]
    fn an_expired_sweep_needs_no_test_run_id() {
        let cli = parse_without_env(&["mriya-janitor", "--project-id", "p", "--expired"])
            .expect("an expired sweep should parse");

        assert!(cli.expired);
        assert!(cli.test_run_id.is_none());
    }

    #[test]
    fn the_default_mode_requires_a_test_run_id() {
        let err = parse_without_env(&["mriya-janitor", "--project-id", "p"])
            .expect_err("the default mode must require a test-run id");

        assert!(err.to_string().contains("test-run-id"), "{err}");
    }

    #[test]
    fn a_dry_run_requires_the_expired_mode() {
        let err = parse_without_env(&[
            "mriya-janitor",
            "--project-id",
            "p",
            "--test-run-id",
            "t",
            "--dry-run",
        ])
        .expect_err("a dry run must be an expired sweep");

        assert!(err.to_string().contains("expired"), "{err}");
    }

    #[test]
    fn the_test_run_id_still_reads_its_environment_variable() {
        let command = Cli::command();
        let arg = command
            .get_arguments()
            .find(|arg| arg.get_id() == "test_run_id")
            .expect("the test-run-id argument should exist");

        assert_eq!(arg.get_env(), Some(OsStr::new(TEST_RUN_ID_ENV)));
    }
}
