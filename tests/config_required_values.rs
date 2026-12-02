//! Integration tests for the v0.12.0 required-value report.
//!
//! The derived loader reports absent required fields as an ordered
//! `MissingRequiredValues` document. These tests drive the real loader with
//! injected sources, so they stay isolated from the process environment.

mod config_support;

use anyhow::{Context as _, bail, ensure};
use config_support::{Workspace, shared_env};
use mriya::{InitConfig, ScalewayConfig, SyncConfig};
use ortho_config::{OrthoConfig, OrthoError};

/// Canary secret that a missing-value report must never echo.
const CANARY: &str = "SCWSECRETKEY-CANARY-DO-NOT-ECHO";

/// Loads `T` through discovery with `selector` as `MRIYA_CONFIG_PATH`. An
/// empty selector keeps automatic discovery enabled.
fn load_with_selector<T>(
    workspace: &Workspace,
    selector: &str,
    extra_env: &[(&str, &str)],
) -> anyhow::Result<T>
where
    T: OrthoConfig,
{
    load_typed(workspace, selector, extra_env)
        .map_err(|err| anyhow::anyhow!("configuration failed: {err}"))
}

/// Loads `T` and preserves the typed `OrthoError` for variant assertions.
fn load_typed<T>(
    workspace: &Workspace,
    selector: &str,
    extra_env: &[(&str, &str)],
) -> ortho_config::OrthoResult<T>
where
    T: OrthoConfig,
{
    let vars = [
        ("HOME", workspace.home.as_str()),
        ("XDG_CONFIG_HOME", workspace.home.as_str()),
        ("XDG_CONFIG_DIRS", workspace.home.as_str()),
        ("MRIYA_CONFIG_PATH", selector),
    ];
    let mut all = vars.to_vec();
    all.extend_from_slice(extra_env);
    let (discovery, merge) = shared_env(&all, &workspace.root);
    T::load_from_iter_with_sources(["mriya"], discovery, merge)
}

/// Both required fields are reported in declaration order, with their
/// environment and file routes. This is the v0.12.0 `MissingRequiredValues`
/// report replacing the earlier Serde failure.
#[test]
fn missing_required_values_are_reported_in_declaration_order() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;

    let Err(err) = load_with_selector::<ScalewayConfig>(&workspace, "", &[]) else {
        bail!("a configuration with no required values must fail");
    };
    let message = err.to_string();

    for expected in [
        "The following value(s) are missing:",
        "`secret_key`",
        "`default_project_id`",
        "SCW_SECRET_KEY=<value>",
        "SCW_DEFAULT_PROJECT_ID=<value>",
        "secret_key = \"<value>\"",
        "default_project_id = \"<value>\"",
    ] {
        ensure!(
            message.contains(expected),
            "{expected:?} should appear in the missing-value report: {message}"
        );
    }

    let secret = message
        .find("`secret_key`")
        .context("the secret key should be listed")?;
    let project = message
        .find("`default_project_id`")
        .context("the project ID should be listed")?;
    ensure!(
        secret < project,
        "secret_key should be listed before default_project_id: {message}"
    );
    Ok(())
}

/// The failure is the typed `MissingRequiredValues` variant, not only a
/// formatted message.
#[test]
fn missing_required_values_return_the_typed_report() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;

    let Err(err) = load_typed::<ScalewayConfig>(&workspace, "", &[]) else {
        bail!("a configuration with no required values must fail");
    };
    ensure!(
        matches!(err.as_ref(), OrthoError::MissingRequiredValues(_)),
        "expected MissingRequiredValues, got {err}"
    );
    Ok(())
}

/// A missing-value report carries paths and routes only. A supplied secret
/// must never be echoed, and supplying one required value must not hide the
/// other.
#[test]
fn missing_required_values_do_not_echo_supplied_values() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;

    let Err(err) =
        load_with_selector::<ScalewayConfig>(&workspace, "", &[("SCW_SECRET_KEY", CANARY)])
    else {
        bail!("the absent project ID must fail the load");
    };
    let message = err.to_string();

    ensure!(
        message.contains("`default_project_id`"),
        "the absent project ID should be reported: {message}"
    );
    ensure!(
        !message.contains("`secret_key`"),
        "the supplied secret key should not be reported missing: {message}"
    );
    ensure!(
        !message.contains(CANARY),
        "the report must not echo a supplied secret value: {message}"
    );
    Ok(())
}

/// Supplying only the required keys and one defaulted-field override leaves
/// the other documented defaults in place. The overridden zone proves the
/// loader read a file value rather than a default, and `InitConfig` proves
/// the third configuration type also loads.
#[test]
fn documented_defaults_apply_when_only_required_values_are_supplied() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;
    workspace.write(
        "mriya.toml",
        concat!(
            "secret_key = \"secret\"\n",
            "default_project_id = \"project-override\"\n",
            "default_zone = \"nl-ams-1\"\n"
        ),
    )?;

    let config = load_with_selector::<ScalewayConfig>(&workspace, workspace.config.as_str(), &[])?;
    let sync = load_with_selector::<SyncConfig>(&workspace, workspace.config.as_str(), &[])?;
    let init = load_with_selector::<InitConfig>(&workspace, workspace.config.as_str(), &[])?;

    ensure!(config.default_project_id == "project-override");
    ensure!(config.default_zone == "nl-ams-1");
    ensure!(config.default_instance_type == "DEV1-S");
    ensure!(config.default_image == "Ubuntu 24.04 Noble Numbat");
    ensure!(config.default_architecture == "x86_64");
    ensure!(sync.volume_mount_path == mriya::sync::DEFAULT_VOLUME_MOUNT_PATH);
    ensure!(sync.rsync_bin == "rsync");
    ensure!(sync.ssh_user == "root");
    ensure!(init.volume_size_gb == 20);
    Ok(())
}

/// A file with only the two required keys leaves every documented default in
/// place across all three configuration types.
#[test]
fn two_key_file_applies_every_documented_default() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;
    workspace.write(
        "mriya.toml",
        "secret_key = \"secret\"\ndefault_project_id = \"project\"\n",
    )?;

    let config = load_with_selector::<ScalewayConfig>(&workspace, workspace.config.as_str(), &[])?;
    let sync = load_with_selector::<SyncConfig>(&workspace, workspace.config.as_str(), &[])?;
    let init = load_with_selector::<InitConfig>(&workspace, workspace.config.as_str(), &[])?;

    ensure!(config.default_zone == "fr-par-1");
    ensure!(config.default_instance_type == "DEV1-S");
    ensure!(config.default_image == "Ubuntu 24.04 Noble Numbat");
    ensure!(config.default_architecture == "x86_64");
    ensure!(sync.volume_mount_path == mriya::sync::DEFAULT_VOLUME_MOUNT_PATH);
    ensure!(sync.rsync_bin == "rsync");
    ensure!(sync.ssh_user == "root");
    ensure!(init.volume_size_gb == 20);
    Ok(())
}
