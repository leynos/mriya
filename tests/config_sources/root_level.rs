//! File-shape tests for the configuration loader.
//!
//! The loader reads root-level keys and ignores section tables, so these
//! tests pin both the accepted shape and the ignored one.

use anyhow::{bail, ensure};
use mriya::ScalewayConfig;

use super::{Subject, Workspace, load};

#[test]
fn scaleway_config_reads_root_level_file_keys() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;
    workspace.write(
        "mriya.toml",
        concat!(
            "secret_key = \"secret\"\n",
            "default_project_id = \"project\"\n",
            "default_zone = \"nl-ams-1\"\n",
            "boot_volume_type = \"l_ssd\"\n",
            "boot_volume_size_gb = 20\n"
        ),
    )?;

    let config = load::<ScalewayConfig>(&workspace, Subject::ScalewayZone, &[], &[])?;

    ensure!(config.secret_key == "secret", "secret key should load");
    ensure!(
        config.default_zone == "nl-ams-1",
        "zone should load, got {}",
        config.default_zone
    );
    ensure!(
        config.boot_volume_type.as_deref() == Some("l_ssd"),
        "boot volume type should load, got {:?}",
        config.boot_volume_type
    );
    ensure!(
        config.boot_volume_size_gb == Some(20),
        "boot volume size should load, got {:?}",
        config.boot_volume_size_gb
    );
    Ok(())
}

#[test]
fn scaleway_config_ignores_sectioned_file_keys() -> anyhow::Result<()> {
    let workspace = Workspace::new()?;
    workspace.write(
        "mriya.toml",
        "[scaleway]\nsecret_key = \"secret\"\ndefault_project_id = \"project\"\n",
    )?;

    let Err(err) = load::<ScalewayConfig>(&workspace, Subject::ScalewayZone, &[], &[]) else {
        bail!("a sectioned file must not satisfy required credentials");
    };
    let message = err.to_string();

    ensure!(
        message.contains("secret_key"),
        "error should name the missing root-level key: {message}"
    );
    Ok(())
}
