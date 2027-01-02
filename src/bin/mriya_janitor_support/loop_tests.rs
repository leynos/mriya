//! Tests for the production sweep interval loop.
//!
//! The loop is driven with a scripted sweep and captured output streams under
//! a paused Tokio clock, so repeated passes, residue alerts, missed-window
//! notices and the remainder sleep are observed without real waiting or cloud
//! access.

use super::*;

/// Builds a report with one residual failure so it is not clean.
fn non_clean_report() -> ExpirySweepReport {
    ExpirySweepReport {
        failures: vec![mriya::cleanup::ResidualResource::new(
            mriya::ownership::ResourceRef::server("srv-left", "zone"),
            "denied",
        )],
        ..ExpirySweepReport::default()
    }
}

/// Builds the report for pass number `pass`, starting at one.
fn report_for_pass(pass: usize) -> ExpirySweepReport {
    if pass == 1 {
        non_clean_report()
    } else {
        ExpirySweepReport::default()
    }
}

/// Two passes run, and the non-clean pass raises an alert while the clean pass
/// does not.
#[tokio::test(start_paused = true)]
async fn repeated_sweeps_alert_only_for_non_clean_reports() -> anyhow::Result<()> {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut passes = 0_usize;
    {
        let mut output = LoopOutput {
            stdout: &mut stdout,
            stderr: &mut stderr,
        };
        let sweep = || {
            passes += 1;
            let report = report_for_pass(passes);
            std::future::ready(Ok(report))
        };
        let outcome = run_sweep_loop(sweep, Duration::from_secs(1), Some(2), &mut output).await;
        outcome.map_err(anyhow::Error::msg)?;
    }

    anyhow::ensure!(passes == 2, "both passes must run, saw {passes}");
    let warnings = String::from_utf8(stderr)?;
    anyhow::ensure!(
        warnings.matches("production sweep alert:").count() == 1,
        "only the non-clean pass may alert: {warnings}"
    );
    let reports = String::from_utf8(stdout)?;
    anyhow::ensure!(
        reports.matches("production sweep complete:").count() == 2,
        "each pass prints one report: {reports}"
    );
    Ok(())
}

/// A sweep that runs past its interval reports the missed window.
#[tokio::test(start_paused = true)]
async fn a_sweep_that_overruns_its_interval_reports_the_missed_window() -> anyhow::Result<()> {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    {
        let mut output = LoopOutput {
            stdout: &mut stdout,
            stderr: &mut stderr,
        };
        run_sweep_loop(
            || async {
                tokio::time::advance(Duration::from_secs(2)).await;
                Ok(ExpirySweepReport::default())
            },
            Duration::from_secs(1),
            Some(1),
            &mut output,
        )
        .await
        .map_err(anyhow::Error::msg)?;
    }

    let warnings = String::from_utf8(stderr)?;
    anyhow::ensure!(
        warnings.contains("production sweep missed its window"),
        "an overrun must be reported: {warnings}"
    );
    Ok(())
}

/// A sweep that finishes early sleeps for the rest of its interval.
#[tokio::test(start_paused = true)]
async fn an_on_time_sweep_sleeps_for_the_remainder_of_its_interval() -> anyhow::Result<()> {
    let started = tokio::time::Instant::now();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    {
        let mut output = LoopOutput {
            stdout: &mut stdout,
            stderr: &mut stderr,
        };
        run_sweep_loop(
            || async { Ok(ExpirySweepReport::default()) },
            Duration::from_secs(5),
            Some(1),
            &mut output,
        )
        .await
        .map_err(anyhow::Error::msg)?;
    }

    anyhow::ensure!(
        started.elapsed() == Duration::from_secs(5),
        "the loop must sleep for the interval remainder"
    );
    Ok(())
}

/// A sweep error ends the loop and is propagated.
#[tokio::test(start_paused = true)]
async fn a_sweep_error_ends_the_loop() -> anyhow::Result<()> {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut output = LoopOutput {
        stdout: &mut stdout,
        stderr: &mut stderr,
    };

    let error = run_sweep_loop(
        || async { Err(String::from("sweep failed")) },
        Duration::from_secs(1),
        Some(3),
        &mut output,
    )
    .await;

    anyhow::ensure!(
        error.as_ref().err().map(String::as_str) == Some("sweep failed"),
        "the sweep error must propagate: {error:?}"
    );
    Ok(())
}
