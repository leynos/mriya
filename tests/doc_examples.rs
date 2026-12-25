//! Executes the marked examples in the user guide.
//!
//! The documentation style guide requires every tested fence to carry a stable
//! `tested-example` identifier and to be exercised from the shipped text. This
//! module is the loader for the user guide: it extracts each marked fence,
//! rejects a duplicate or unterminated one, and exercises the examples instead
//! of trusting copied fixtures.

use std::collections::BTreeSet;

use anyhow::{Context as _, bail, ensure};
use mriya::{InitConfig, ScalewayConfig, sync::SyncConfig};
use ortho_config::MergeComposer;

/// The user guide as shipped.
const USER_GUIDE: &str = include_str!("../docs/users-guide.md");

#[path = "common/isolated_binary.rs"]
mod isolated_binary;

#[path = "common/test_binary.rs"]
mod test_binary;

#[path = "common/test_constants.rs"]
mod test_constants;

#[path = "doc_examples/commands.rs"]
mod commands;

/// One fenced example preceded by a `tested-example` marker.
struct Example {
    /// Stable identifier from the marker comment.
    identifier: String,
    /// Language tag after the opening fence.
    language: String,
    /// Fence contents, one line per element.
    body: String,
}

/// Returns the identifier when `line` is a tested-example marker.
fn marker_identifier(line: &str) -> Option<&str> {
    line.strip_prefix("<!-- tested-example: ")
        .and_then(|rest| rest.strip_suffix(" -->"))
}

/// Reads the opening fence, skipping the blank line Markdown requires.
fn opening_fence<'a, I>(lines: &mut I, identifier: &str) -> anyhow::Result<&'a str>
where
    I: Iterator<Item = &'a str>,
{
    loop {
        let candidate = lines
            .next()
            .with_context(|| format!("marker {identifier} should be followed by a fence"))?;
        if !candidate.trim().is_empty() {
            return Ok(candidate);
        }
    }
}

/// Reads a fenced body until the closing fence.
fn fenced_body<'a, I>(lines: &mut I, identifier: &str) -> anyhow::Result<String>
where
    I: Iterator<Item = &'a str>,
{
    let mut body = String::new();
    for content in lines {
        if content == "```" {
            return Ok(body);
        }
        body.push_str(content);
        body.push('\n');
    }
    bail!("unterminated fence for {identifier}")
}

/// Extracts every marked fence, rejecting duplicates and unterminated fences.
fn marked_examples(markdown: &str) -> anyhow::Result<Vec<Example>> {
    let mut examples = Vec::new();
    let mut seen = BTreeSet::new();
    let mut lines = markdown.lines();
    while let Some(line) = lines.next() {
        let Some(identifier) = marker_identifier(line) else {
            continue;
        };
        ensure!(
            seen.insert(identifier.to_owned()),
            "duplicate tested-example identifier {identifier}"
        );
        let fence = opening_fence(&mut lines, identifier)?;
        let language = fence.strip_prefix("```").with_context(|| {
            format!("marker {identifier} should be followed by a fence, got {fence:?}")
        })?;
        let body = fenced_body(&mut lines, identifier)?;
        examples.push(Example {
            identifier: identifier.to_owned(),
            language: language.to_owned(),
            body,
        });
    }
    Ok(examples)
}

/// Finds one marked example by identifier.
fn example<'a>(examples: &'a [Example], identifier: &str) -> anyhow::Result<&'a Example> {
    examples
        .iter()
        .find(|candidate| candidate.identifier == identifier)
        .with_context(|| format!("missing tested-example {identifier}"))
}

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
        max_lifetime_minutes: 120,
    }
}

#[test]
fn marked_user_guide_examples_are_unique_and_exercised() -> anyhow::Result<()> {
    let examples = marked_examples(USER_GUIDE)?;
    ensure!(
        !examples.is_empty(),
        "the guide should carry marked examples"
    );

    let missing = example(&examples, "users-config-missing-field")?;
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

    let size = example(&examples, "users-init-volume-size")?;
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

    let known_hosts = example(&examples, "ssh-known-hosts-quoted-path")?;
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

    check_lifetime_example(&examples)?;
    commands::check_manifest_examples(&examples)?;
    commands::check_janitor_expired_example(&examples)?;
    Ok(())
}

/// The documented Scaleway defaults, so a one-key fragment can be merged.
fn scaleway_defaults() -> serde_json::Value {
    serde_json::json!({
        "secret_key": "secret",
        "default_project_id": "project",
        "default_zone": "fr-par-1",
        "default_instance_type": "DEV1-S",
        "default_image": "Ubuntu 24.04 Noble Numbat",
        "default_architecture": "x86_64",
        "max_lifetime_minutes": 120,
    })
}

/// Checks the bounded-lifetime example through the real configuration loader.
///
/// Kept out of the main test so the shared checklist stays under the line
/// limit and the two `layer` bindings are not mistaken for one another.
fn check_lifetime_example(examples: &[Example]) -> anyhow::Result<()> {
    let lifetime = example(examples, "users-lifetime-max-minutes")?;
    ensure!(
        lifetime.language == "toml",
        "the lifetime example should be TOML, got {:?}",
        lifetime.language
    );
    let layer: serde_json::Value = ortho_config::toml::from_str(&lifetime.body)
        .context("the lifetime example should parse as TOML")?;
    let mut composer = MergeComposer::new();
    composer.push_defaults(scaleway_defaults());
    composer.push_file(layer, None);
    let config = ScalewayConfig::merge_from_layers(composer.layers())
        .context("the lifetime fragment should merge over the Scaleway defaults")?;
    ensure!(
        config.max_lifetime_minutes == 60,
        "the example should set the root-level max_lifetime_minutes to 60, got {}",
        config.max_lifetime_minutes
    );
    ensure!(
        config.validate().is_ok(),
        "the documented lifetime should validate"
    );
    Ok(())
}
