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
use mockable::DefaultEnv;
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
    #[arg(long)]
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
        runtime.block_on(production_main(cli, &DefaultEnv))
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

/// Resolves the production secret key, preferring `--secret-key`.
///
/// The fallback reads `SCW_SECRET_KEY` through the injected environment, so
/// the named read stays inside the environment boundary and tests can supply
/// a mock. An undecodable value is reported rather than treated as absent.
fn resolve_secret_key(cli_key: Option<String>, env: &impl mockable::Env) -> Result<String, String> {
    if let Some(key) = cli_key {
        return Ok(key);
    }
    match env.raw("SCW_SECRET_KEY") {
        Ok(value) => Ok(value),
        Err(std::env::VarError::NotPresent) => Ok(String::new()),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err(String::from("SCW_SECRET_KEY is not valid Unicode"))
        }
    }
}

/// Runs the production expiry sweep once or on an interval.
async fn production_main(cli: Cli, env: &impl mockable::Env) -> Result<(), String> {
    let secret_key = resolve_secret_key(cli.secret_key, env)?;
    let config = ProductionJanitorConfig::new(cli.project_id, cli.zones, secret_key)
        .map_err(|err| err.to_string())?;
    let janitor = ProductionJanitor::new(&config).map_err(|err| err.to_string())?;
    run_production(&janitor, Duration::from_secs(cli.interval_seconds)).await
}

/// Runs the production sweep once when `interval` is zero, otherwise on a loop.
async fn run_production(janitor: &ProductionJanitor, interval: Duration) -> Result<(), String> {
    if interval.is_zero() {
        let report = run_sweep(janitor).await?;
        print_report(&report)?;
        if !report.is_clean() {
            return Err(format_summary(&report));
        }
        return Ok(());
    }
    run_loop(janitor, interval).await
}

/// Runs production sweeps until the interval loop is interrupted.
async fn run_loop(janitor: &ProductionJanitor, interval: Duration) -> Result<(), String> {
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    let mut output = LoopOutput {
        stdout: &mut stdout,
        stderr: &mut stderr,
    };
    run_sweep_loop(|| run_sweep(janitor), interval, None, &mut output).await
}

/// Output streams the production sweep loop writes to.
///
/// Injection keeps the loop testable without capturing the process's real
/// streams.
struct LoopOutput<'a> {
    /// Destination for sweep reports.
    stdout: &'a mut dyn std::io::Write,
    /// Destination for alerts and missed-window notices.
    stderr: &'a mut dyn std::io::Write,
}

/// Runs sweeps on `interval`, alerting on residue or an overrun.
///
/// `max_passes` stops the loop after that many sweeps; `None` runs until the
/// process is interrupted.
async fn run_sweep_loop<F, Fut>(
    mut sweep: F,
    interval: Duration,
    max_passes: Option<usize>,
    output: &mut LoopOutput<'_>,
) -> Result<(), String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<ExpirySweepReport, String>>,
{
    let mut passes = 0;
    loop {
        let started = tokio::time::Instant::now();
        let report = sweep().await?;
        print_report_to(output.stdout, &report)?;
        if !report.is_clean() {
            writeln!(
                output.stderr,
                "production sweep alert: {}",
                format_summary(&report)
            )
            .map_err(|err| err.to_string())?;
        }
        let elapsed = started.elapsed();
        if elapsed > interval {
            writeln!(
                output.stderr,
                "production sweep missed its window: ran for {elapsed:?}, interval is {interval:?}"
            )
            .map_err(|err| err.to_string())?;
        }
        let remaining = interval.saturating_sub(elapsed);
        if !remaining.is_zero() {
            tokio::time::sleep(remaining).await;
        }
        passes += 1;
        if max_passes == Some(passes) {
            return Ok(());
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
    print_report_to(&mut std::io::stdout(), report)
}

/// Writes a report to `writer`.
fn print_report_to<W: std::io::Write + ?Sized>(
    writer: &mut W,
    report: &ExpirySweepReport,
) -> Result<(), String> {
    writeln!(
        writer,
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
            writer,
            "residual {} {}/{}: {}",
            failure.resource.kind(),
            failure.resource.id(),
            failure.resource.zone(),
            failure.cause
        )
        .map_err(|err| err.to_string())?;
    }
    for cause in &report.causes {
        writeln!(writer, "failure: {cause}").map_err(|err| err.to_string())?;
    }
    for warning in &report.warnings {
        writeln!(writer, "warning: {warning}").map_err(|err| err.to_string())?;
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

#[cfg(test)]
#[path = "mriya_janitor_support/tests.rs"]
mod binary_tests;

#[cfg(test)]
#[path = "mriya_janitor_support/loop_tests.rs"]
mod binary_loop_tests;

#[cfg(test)]
mod tests {
    //! Unit tests for secret-key resolution and CLI parsing.

    use std::collections::HashMap;

    use clap::Parser;
    use mockable::MockEnv;

    use super::*;

    /// Builds a mock environment answering `raw` from a fixed table.
    fn mock_env(pairs: &[(&str, &str)]) -> MockEnv {
        let table: HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        let for_raw = table.clone();
        let mut env = MockEnv::new();
        env.expect_string()
            .returning(move |key| table.get(key).cloned());
        env.expect_raw().returning(move |key| {
            for_raw
                .get(key)
                .cloned()
                .ok_or(std::env::VarError::NotPresent)
        });
        env
    }

    /// Builds a mock environment whose `raw` answers through `responds`.
    fn mock_env_with_raw(
        responds: impl Fn(&str) -> Result<String, std::env::VarError> + Send + Sync + 'static,
    ) -> MockEnv {
        let shared = std::sync::Arc::new(responds);
        let for_raw = std::sync::Arc::clone(&shared);
        let mut env = MockEnv::new();
        env.expect_raw().returning(move |key| for_raw(key));
        env.expect_string().returning(move |key| shared(key).ok());
        env
    }

    #[test]
    fn a_cli_secret_key_wins_over_the_environment() {
        let env = mock_env(&[("SCW_SECRET_KEY", "from-env")]);
        let key =
            resolve_secret_key(Some(String::from("from-cli")), &env).expect("the CLI key resolves");
        assert_eq!(key, "from-cli");
    }

    #[test]
    fn the_environment_supplies_the_secret_key_fallback() {
        let env = mock_env(&[("SCW_SECRET_KEY", "from-env")]);
        let key = resolve_secret_key(None, &env).expect("the environment key resolves");
        assert_eq!(key, "from-env");
    }

    #[test]
    fn an_absent_secret_key_stays_empty_for_config_validation() {
        let env = mock_env(&[]);
        let key = resolve_secret_key(None, &env).expect("absence is not a decoding error");
        assert!(key.is_empty(), "{key:?}");
    }

    #[test]
    fn an_undecodable_secret_key_is_an_error() {
        let env = mock_env_with_raw(|_| {
            Err(std::env::VarError::NotUnicode(std::ffi::OsString::from(
                "bad",
            )))
        });
        let error = resolve_secret_key(None, &env).expect_err("undecodable is an error");
        assert!(error.contains("not valid Unicode"), "{error}");
    }

    #[test]
    fn parsing_does_not_read_the_secret_from_the_environment() {
        let cli = Cli::try_parse_from(["mriya-janitor", "--project-id", "proj", "--production"])
            .expect("the CLI parses without a secret");
        assert!(cli.secret_key.is_none());
    }
}
