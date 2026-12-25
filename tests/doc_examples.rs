//! Executes the marked examples in the user guide.
//!
//! The documentation style guide requires every tested fence to carry a stable
//! `tested-example` identifier and to be exercised from the shipped text. This
//! module is the loader for the user guide: it extracts each marked fence and
//! exercises the examples instead of trusting copied fixtures.

use std::{
    io::Write as _,
    process::{Command, Stdio},
};

use anyhow::{Context as _, bail, ensure};
use mriya::{InitConfig, ScalewayConfig, sync::SyncConfig};
use ortho_config::MergeComposer;

#[path = "common/marked_example.rs"]
mod marked_example;

use marked_example::{marked_example, marked_examples};

/// The user guide as shipped.
const USER_GUIDE: &str = include_str!("../docs/users-guide.md");

/// Placeholder public key used by the documented shell example.
const EXAMPLE_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExampleKeyMaterial mriya-ephemeral-1234";

/// The documented sync defaults, so a one-key fragment can be merged.
///
/// `SyncConfig` derives `Deserialize` without serde defaults; its defaults are
/// applied by the ortho-config loader from the field attributes. This layer
/// mirrors those attributes so the guide's fragment can be parsed as the real
/// configuration type.
fn sync_defaults() -> serde_json::Value {
    serde_json::json!({
        "rsync_bin": "rsync",
        "ssh_bin": "ssh",
        "ssh_user": "root",
        "remote_path": mriya::sync::DEFAULT_REMOTE_PATH,
        "ssh_batch_mode": true,
        "ssh_strict_host_key_checking": false,
        "ssh_known_hosts_file": "/dev/null",
        "volume_mount_path": mriya::sync::DEFAULT_VOLUME_MOUNT_PATH,
        "route_build_caches": true,
        "create_cache_directories": true,
        "ssh_access": "project-key",
        "ssh_identities_only": false,
    })
}

/// A configuration whose only invalid field is the blank secret key.
fn blank_secret_key_config() -> ScalewayConfig {
    ScalewayConfig {
        access_key: None,
        secret_key: String::new(),
        default_organization_id: None,
        default_project_id: String::from("project"),
        default_zone: String::from("fr-par-1"),
        default_instance_type: String::from("DEV1-S"),
        default_image: String::from("ubuntu"),
        default_architecture: String::from("x86_64"),
        boot_volume_type: None,
        boot_volume_size_gb: None,
        default_volume_id: None,
        cloud_init_user_data: None,
        cloud_init_user_data_file: None,
    }
}

#[test]
fn marked_user_guide_examples_are_unique_and_exercised() -> anyhow::Result<()> {
    let examples = marked_examples(USER_GUIDE).map_err(anyhow::Error::msg)?;
    ensure!(
        !examples.is_empty(),
        "the guide should carry marked examples"
    );

    let missing =
        marked_example(USER_GUIDE, "users-config-missing-field").map_err(anyhow::Error::msg)?;
    ensure!(
        missing.language == "text",
        "the missing-field example should be text, got {:?}",
        missing.language
    );
    let Err(err) = blank_secret_key_config().validate() else {
        bail!("a blank secret key should fail validation");
    };
    ensure!(
        err.to_string().trim().ends_with(missing.body.trim()),
        "the rendered error should end with the documented guidance: doc={:?} rendered={:?}",
        missing.body.trim(),
        err.to_string().trim()
    );

    let size = marked_example(USER_GUIDE, "users-init-volume-size").map_err(anyhow::Error::msg)?;
    ensure!(
        size.language == "toml",
        "the volume-size example should be TOML, got {:?}",
        size.language
    );
    let config: InitConfig =
        ortho_config::toml::from_str(&size.body).context("the example should parse as TOML")?;
    ensure!(
        config.volume_size_gb == 50,
        "the example should request 50 GiB, got {}",
        config.volume_size_gb
    );
    ensure!(
        config.validate().is_ok(),
        "the documented size should validate"
    );

    let known_hosts =
        marked_example(USER_GUIDE, "ssh-known-hosts-quoted-path").map_err(anyhow::Error::msg)?;
    ensure!(
        known_hosts.language == "toml",
        "the known-hosts example should be TOML, got {:?}",
        known_hosts.language
    );
    let layer: serde_json::Value = ortho_config::toml::from_str(&known_hosts.body)
        .context("the known-hosts example should parse as TOML")?;
    let mut composer = MergeComposer::new();
    composer.push_defaults(sync_defaults());
    composer.push_file(layer, None);
    let sync = SyncConfig::merge_from_layers(composer.layers())
        .context("the known-hosts fragment should merge over the sync defaults")?;
    ensure!(
        sync.ssh_known_hosts_file == "\"/home/me/known hosts/mriya_known_hosts\"",
        "the example should keep the inner quotes OpenSSH needs, got {:?}",
        sync.ssh_known_hosts_file
    );
    Ok(())
}

/// The documented key-installation shell script matches the renderer for the
/// placeholder key and recommended `root` user, and parses as POSIX shell.
#[test]
fn the_documented_key_script_matches_the_renderer_and_parses() -> anyhow::Result<()> {
    let example =
        marked_example(USER_GUIDE, "ssh-key-script-example").map_err(anyhow::Error::msg)?;
    ensure!(
        example.language == "sh",
        "the key-script example should be shell, got {:?}",
        example.language
    );
    let rendered = mriya::ssh_access::render_install_script(
        EXAMPLE_KEY,
        &mriya::ssh_access::KeyAccounts::for_user("root"),
    );
    ensure!(
        example.body == rendered,
        "the documented script must match the renderer output"
    );

    let mut child = Command::new("sh")
        .arg("-n")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("sh should start")?;
    let mut stdin = child.stdin.take().context("sh stdin should be piped")?;
    stdin.write_all(example.body.as_bytes())?;
    drop(stdin);
    let output = child.wait_with_output().context("sh -n should finish")?;
    ensure!(
        output.status.success(),
        "sh -n rejected the documented script: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}
