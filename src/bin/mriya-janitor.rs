//! Scaleway janitor for Mriya.
//!
//! In its default mode this binary deletes any Scaleway resources tagged with
//! `mriya-test-run-<MRIYA_TEST_RUN_ID>` and verifies the set is empty. With
//! `--production` it runs the production expiry sweep using the Scaleway HTTP
//! API and the shared ownership-aware cleanup routine.

use std::{
    io::Write as _,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use clap::Parser;
use mriya::{
    janitor::{
        DEFAULT_SCW_BIN,
        Janitor,
        JanitorConfig,
        ProductionJanitor,
        ProductionJanitorConfig,
        TEST_RUN_ID_ENV,
    },
    scaleway::ExpirySweepReport,
};

/// Command-line arguments for the janitor.
#[derive(Debug, Parser)]
#[command(
    name = "mriya-janitor",
    about = "Delete Scaleway test resources or sweep expired production runs"
)]
struct Cli {
    /// Scaleway project id used to scope discovery.
    #[arg(long, env = "SCW_DEFAULT_PROJECT_ID")]
    project_id: String,
    /// Test run id used to compute the tag (`mriya-test-run-<id>`).
    #[arg(long, env = TEST_RUN_ID_ENV, required_unless_present = "production")]
    test_run_id: Option<String>,
    /// Path to the Scaleway CLI binary used in test-run mode.
    #[arg(long, default_value = DEFAULT_SCW_BIN)]
    scw_bin: String,
    /// Run the production expiry sweep instead of the test-run sweeper.
    #[arg(long)]
    production: bool,
    /// Zone the production sweep may inspect; repeat or separate with commas.
    #[arg(long = "zone", value_delimiter = ',', action = clap::ArgAction::Append)]
    zones: Vec<String>,
    /// Scaleway API secret key used in production mode.
    #[arg(long, env = "SCW_SECRET_KEY")]
    secret_key: Option<String>,
    /// Repeat the production sweep every N seconds (0 runs it once).
    #[arg(long, default_value_t = 0)]
    interval_seconds: u64,
}

fn main() -> Result<(), String> {
    let cli = Cli::parse();
    if cli.production {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|err| format!("failed to start async runtime: {err}"))?;
        runtime.block_on(production_main(cli))
    } else {
        test_run_main(cli)
    }
}

/// Runs the original `scw`-based test-run janitor.
fn test_run_main(cli: Cli) -> Result<(), String> {
    let test_run_id = cli
        .test_run_id
        .ok_or_else(|| String::from("missing --test-run-id"))?;
    let config = JanitorConfig::new(cli.project_id, test_run_id, cli.scw_bin)
        .map_err(|err| err.to_string())?;
    let janitor = Janitor::with_process_runner(config);
    let summary = janitor.sweep().map_err(|err| err.to_string())?;
    writeln!(
        std::io::stdout(),
        "janitor sweep complete: deleted_servers={}, deleted_volumes={}",
        summary.deleted_servers,
        summary.deleted_volumes
    )
    .map_err(|err| err.to_string())?;
    Ok(())
}

/// Runs the production expiry sweep once or on an interval.
async fn production_main(cli: Cli) -> Result<(), String> {
    let config = ProductionJanitorConfig::new(
        cli.project_id,
        cli.zones,
        cli.secret_key.unwrap_or_default(),
    )
    .map_err(|err| err.to_string())?;
    let janitor = ProductionJanitor::new(&config).map_err(|err| err.to_string())?;
    if cli.interval_seconds == 0 {
        let report = run_sweep(&janitor).await?;
        print_report(&report)?;
        if !report.is_clean() {
            return Err(format_summary(&report));
        }
        return Ok(());
    }
    run_loop(&janitor, Duration::from_secs(cli.interval_seconds)).await
}

/// Runs production sweeps until the interval loop is interrupted.
async fn run_loop(janitor: &ProductionJanitor, interval: Duration) -> Result<(), String> {
    loop {
        let started = tokio::time::Instant::now();
        let report = run_sweep(janitor).await?;
        print_report(&report)?;
        if !report.is_clean() {
            writeln!(
                std::io::stderr(),
                "production sweep alert: {}",
                format_summary(&report)
            )
            .map_err(|err| err.to_string())?;
        }
        let elapsed = started.elapsed();
        if elapsed > interval {
            writeln!(
                std::io::stderr(),
                "production sweep missed its window: ran for {elapsed:?}, interval is {interval:?}"
            )
            .map_err(|err| err.to_string())?;
        }
        let remaining = interval.saturating_sub(elapsed);
        if !remaining.is_zero() {
            tokio::time::sleep(remaining).await;
        }
    }
}

/// Performs one sweep at the current Unix time.
async fn run_sweep(janitor: &ProductionJanitor) -> Result<ExpirySweepReport, String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|err| format!("system clock is before the Unix epoch: {err}"))?
        .as_secs();
    Ok(janitor.sweep(now).await)
}

/// Writes a report to stdout.
fn print_report(report: &ExpirySweepReport) -> Result<(), String> {
    writeln!(
        std::io::stdout(),
        "production sweep complete: swept_runs={}, removed={}, preserved={}, failures={}, warnings={}",
        report.swept_runs.len(),
        report.removed.len(),
        report.preserved.len(),
        report.failures.len(),
        report.warnings.len(),
    )
    .map_err(|err| err.to_string())?;
    for failure in &report.failures {
        writeln!(
            std::io::stdout(),
            "residual {} {}/{}: {}",
            failure.resource.kind(),
            failure.resource.id(),
            failure.resource.zone(),
            failure.cause
        )
        .map_err(|err| err.to_string())?;
    }
    for cause in &report.causes {
        writeln!(std::io::stdout(), "failure: {cause}").map_err(|err| err.to_string())?;
    }
    for warning in &report.warnings {
        writeln!(std::io::stdout(), "warning: {warning}").map_err(|err| err.to_string())?;
    }
    Ok(())
}

/// Summarizes a non-clean report for logging and the process exit status.
fn format_summary(report: &ExpirySweepReport) -> String {
    format!(
        "production sweep left {} residual resource(s), {} cause(s), and {} warning(s)",
        report.failures.len(),
        report.causes.len(),
        report.warnings.len()
    )
}
