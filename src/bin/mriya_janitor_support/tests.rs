//! Unit tests for the janitor binary's report and sweep orchestration.
//!
//! The provider is replaced with a scripted runner or a loopback backend, so
//! these tests exercise argument validation, report formatting, the test-run
//! sweep path, and production sweep error handling without cloud access.

use std::collections::HashMap;

use anyhow::{bail, ensure};
use clap::Parser;
use mockable::MockEnv;
use mriya::{
    ScalewayConfig,
    cleanup::ResidualResource,
    janitor::{Janitor, JanitorConfig, ProductionJanitorConfig},
    ownership::ResourceRef,
    scaleway::ExpirySweepReport,
    test_support::{ScriptedRunner, json_servers, json_volumes},
};

use super::*;

/// Builds a mock environment answering `raw` and `string` from a table.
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

/// Parses a janitor CLI invocation, returning clap's message on failure.
fn parse_cli(args: &[&str]) -> Result<Cli, String> {
    Cli::try_parse_from(args).map_err(|error| error.to_string())
}

/// Builds a backend configuration pointed at a closed loopback port.
fn offline_backend() -> Result<mriya::ScalewayBackend, String> {
    let config = ScalewayConfig {
        access_key: None,
        secret_key: String::from("secret"),
        default_organization_id: None,
        default_project_id: String::from("proj"),
        default_zone: String::from("zone"),
        default_instance_type: String::from("DEV1-S"),
        default_image: String::from("Ubuntu 24.04 Noble Numbat"),
        default_architecture: String::from("x86_64"),
        default_volume_id: None,
        boot_volume_type: None,
        boot_volume_size_gb: None,
        cloud_init_user_data: None,
        cloud_init_user_data_file: None,
    };
    mriya::ScalewayBackend::new(config)
        .map_err(|error| error.to_string())
        .map(|backend| {
            backend.with_api_bases(
                "http://127.0.0.1:9/instance/v1",
                "http://127.0.0.1:9/block/v1",
            )
        })
}

/// Builds a production janitor around the offline backend.
fn offline_janitor() -> Result<ProductionJanitor, String> {
    Ok(ProductionJanitor::with_backend(
        offline_backend()?,
        mriya::scaleway::ExpirySweepScope {
            project_id: String::from("proj"),
            zones: vec![String::from("zone")],
        },
    ))
}

#[test]
fn a_missing_test_run_id_is_rejected_before_any_sweep() -> anyhow::Result<()> {
    // Clap rejects the missing flag during parsing, so construct the struct
    // directly to cover the guard in `test_run_main` used by programmatic
    // callers.
    let parsed = Cli {
        project_id: String::from("proj"),
        test_run_id: None,
        scw_bin: String::from("/usr/bin/scw"),
        production: false,
        zones: Vec::new(),
        secret_key: None,
        interval_seconds: 0,
    };

    let Err(error) = test_run_main(parsed) else {
        bail!("a test-run sweep without an id must fail");
    };

    ensure!(error == "missing --test-run-id", "{error}");
    Ok(())
}

#[test]
fn a_blank_project_id_is_rejected_by_the_test_run_configuration() -> anyhow::Result<()> {
    let parsed = parse_cli(&["mriya-janitor", "--project-id", " ", "--test-run-id", "run"])
        .map_err(anyhow::Error::msg)?;

    let Err(error) = test_run_main(parsed) else {
        bail!("a blank project must be rejected");
    };

    ensure!(error.contains("project_id"), "{error}");
    Ok(())
}

#[test]
fn production_configuration_rejects_a_missing_secret_key() -> anyhow::Result<()> {
    let parsed = parse_cli(&[
        "mriya-janitor",
        "--project-id",
        "proj",
        "--zone",
        "zone",
        "--production",
    ])
    .map_err(anyhow::Error::msg)?;

    let Err(error) = ProductionJanitorConfig::new(parsed.project_id, parsed.zones, "") else {
        bail!("a blank secret must be rejected");
    };

    ensure!(error.to_string().contains("secret_key"), "{error}");
    Ok(())
}

#[test]
fn production_configuration_rejects_missing_zones() -> anyhow::Result<()> {
    let parsed = parse_cli(&["mriya-janitor", "--project-id", "proj", "--production"])
        .map_err(anyhow::Error::msg)?;

    let Err(error) = ProductionJanitorConfig::new(parsed.project_id, parsed.zones, "secret") else {
        bail!("a missing zone must be rejected");
    };

    ensure!(error.to_string().contains("zones"), "{error}");
    Ok(())
}

#[test]
fn a_clean_report_prints_zero_counts_and_no_detail_lines() -> anyhow::Result<()> {
    let report = ExpirySweepReport::default();

    print_report(&report).map_err(anyhow::Error::msg)?;

    ensure!(
        format_summary(&report)
            == "production sweep left 0 residual resource(s), 0 cause(s), and 0 warning(s)"
    );
    Ok(())
}

#[test]
fn a_non_clean_report_prints_every_residual_and_cause() -> anyhow::Result<()> {
    let report = ExpirySweepReport {
        swept_runs: vec![String::from("mriya-run-a")],
        removed: vec![ResourceRef::server("srv-gone", "zone")],
        preserved: vec![ResourceRef::instance_volume("vol-kept", "zone")],
        failures: vec![ResidualResource::new(
            ResourceRef::server("srv-left", "zone"),
            "denied",
        )],
        causes: vec![String::from("listing failed")],
        warnings: vec![String::from("tag refused")],
    };

    print_report(&report).map_err(anyhow::Error::msg)?;

    let summary = format_summary(&report);
    ensure!(summary.contains("1 residual resource(s)"), "{summary}");
    ensure!(summary.contains("1 cause(s)"), "{summary}");
    ensure!(summary.contains("1 warning(s)"), "{summary}");
    Ok(())
}

#[tokio::test]
async fn an_offline_sweep_is_not_clean() -> anyhow::Result<()> {
    let janitor = offline_janitor().map_err(anyhow::Error::msg)?;
    let report = janitor.sweep(2_000).await;
    ensure!(!report.is_clean(), "{report:?}");
    Ok(())
}

#[tokio::test]
async fn a_single_production_sweep_over_a_closed_port_reports_a_failure() -> anyhow::Result<()> {
    let janitor = offline_janitor().map_err(anyhow::Error::msg)?;

    let Err(error) = run_production(&janitor, Duration::ZERO).await else {
        bail!("the offline sweep must report a failure");
    };

    ensure!(error.contains("residual resource(s)"), "{error}");
    Ok(())
}

#[tokio::test]
async fn production_main_rejects_a_blank_secret_key() -> anyhow::Result<()> {
    let parsed = parse_cli(&[
        "mriya-janitor",
        "--project-id",
        "proj",
        "--zone",
        "zone",
        "--production",
    ])
    .map_err(anyhow::Error::msg)?;
    let env = mock_env(&[]);

    let Err(error) = production_main(parsed, &env).await else {
        bail!("a blank secret must be rejected");
    };

    ensure!(error.contains("secret_key"), "{error}");
    Ok(())
}

#[tokio::test]
async fn production_main_rejects_a_blank_project_before_contacting_a_provider() -> anyhow::Result<()>
{
    let parsed = parse_cli(&[
        "mriya-janitor",
        "--project-id",
        " ",
        "--zone",
        "zone",
        "--secret-key",
        "secret",
        "--production",
    ])
    .map_err(anyhow::Error::msg)?;
    let env = mock_env(&[]);

    let Err(error) = production_main(parsed, &env).await else {
        bail!("a blank project must be rejected");
    };

    ensure!(error.contains("project_id"), "{error}");
    Ok(())
}

#[tokio::test]
async fn production_main_reads_the_secret_from_the_environment() -> anyhow::Result<()> {
    let parsed = parse_cli(&[
        "mriya-janitor",
        "--project-id",
        " ",
        "--zone",
        "zone",
        "--production",
    ])
    .map_err(anyhow::Error::msg)?;
    let env = mock_env(&[("SCW_SECRET_KEY", "from-env")]);

    let Err(error) = production_main(parsed, &env).await else {
        bail!("the project must be rejected before any sweep");
    };

    ensure!(error.contains("project_id"), "{error}");
    Ok(())
}

#[tokio::test]
async fn production_main_reports_a_missing_zone_before_contacting_a_provider() -> anyhow::Result<()>
{
    let parsed = parse_cli(&[
        "mriya-janitor",
        "--project-id",
        "proj",
        "--secret-key",
        "secret",
        "--production",
    ])
    .map_err(anyhow::Error::msg)?;
    let env = mock_env(&[]);

    let Err(error) = production_main(parsed, &env).await else {
        bail!("a missing zone must be rejected");
    };

    ensure!(error.contains("zones"), "{error}");
    Ok(())
}

#[test]
fn a_test_run_sweep_through_a_scripted_runner_deletes_and_reports() -> anyhow::Result<()> {
    let parsed = parse_cli(&[
        "mriya-janitor",
        "--project-id",
        "proj",
        "--test-run-id",
        "run-1",
        "--scw-bin",
        "/usr/bin/scw",
    ])
    .map_err(anyhow::Error::msg)?;
    let test_run_id = parsed
        .test_run_id
        .ok_or_else(|| anyhow::anyhow!("the test run id is present"))?;
    let config = JanitorConfig::new(parsed.project_id, test_run_id, parsed.scw_bin)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let runner = ScriptedRunner::new();
    runner.push_output(
        Some(0),
        json_servers(&[("srv-a", "fr-par-1", &["mriya-test-run-run-1"])]),
        "",
    );
    runner.push_success();
    runner.push_output(Some(0), json_volumes(&[]), "");
    runner.push_output(Some(0), json_servers(&[]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");
    let janitor = Janitor::new(config, runner);

    let summary = janitor
        .sweep()
        .map_err(|error| anyhow::anyhow!("{error}"))?;

    ensure!(summary.deleted_servers == 1, "{summary:?}");
    ensure!(summary.deleted_volumes == 0, "{summary:?}");
    Ok(())
}
