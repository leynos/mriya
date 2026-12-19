//! Checks documented examples against the production configuration types.

use mriya::{
    InitConfig,
    ScalewayConfig,
    SyncConfig,
    sync::{DEFAULT_REMOTE_PATH, DEFAULT_VOLUME_MOUNT_PATH},
    volume::MIN_VOLUME_SIZE_GB,
};

use crate::Fence;

/// Checks one documented `[init]` example against the real config type.
///
/// Returns whether the example contained an `[init]` table.
pub(crate) fn check_init_example(fence: &Fence, init: &toml::value::Table) -> Result<bool, String> {
    // Reject a misspelt key rather than validating the default it left in
    // place.
    const KNOWN_KEYS: &[&str] = &["volume_size_gb", "volume_tier"];
    for key in init.keys() {
        if !KNOWN_KEYS.contains(&key.as_str()) {
            return Err(format!("example {} documents unknown key {key}", fence.id));
        }
    }
    let size = init
        .get("volume_size_gb")
        .and_then(toml::Value::as_integer)
        .and_then(|raw| u32::try_from(raw).ok())
        .ok_or_else(|| format!("example {} needs an integer size", fence.id))?;
    let tier = match init.get("volume_tier") {
        Some(value) => value
            .as_str()
            .ok_or_else(|| format!("example {} needs a string volume_tier", fence.id))?,
        None => "sbs_5k",
    };
    let config = InitConfig {
        volume_size_gb: size,
        volume_tier: tier.to_owned(),
    };
    config
        .validate()
        .map_err(|error| format!("example {} is invalid: {error}", fence.id))?;
    if u64::from(size) < MIN_VOLUME_SIZE_GB {
        return Err(format!(
            "example {} is below the {MIN_VOLUME_SIZE_GB} GB minimum",
            fence.id
        ));
    }
    Ok(true)
}

/// Checks one documented `[scaleway]` example against the config type.
///
/// Returns whether the example contained a `[scaleway]` table.
pub(crate) fn check_scaleway_example(
    fence: &Fence,
    scaleway: &toml::value::Table,
) -> Result<bool, String> {
    // Every documented key must exist in `ScalewayConfig`; a typo in the
    // guide would otherwise configure nothing.
    const KNOWN_KEYS: &[&str] = &[
        "access_key",
        "secret_key",
        "default_organization_id",
        "default_project_id",
        "default_zone",
        "default_instance_type",
        "default_image",
        "default_architecture",
        "default_volume_id",
    ];
    for key in scaleway.keys() {
        if !KNOWN_KEYS.contains(&key.as_str()) {
            return Err(format!("example {} documents unknown key {key}", fence.id));
        }
    }
    // Deserialize through the production type so a mistyped value fails here.
    // A partial example gets controlled values for the required fields it does
    // not document.
    let mut complete = scaleway.clone();
    complete
        .entry(String::from("secret_key"))
        .or_insert_with(|| toml::Value::String(String::from("documented-placeholder")));
    complete
        .entry(String::from("default_project_id"))
        .or_insert_with(|| {
            toml::Value::String(String::from("00000000-0000-0000-0000-000000000000"))
        });
    let rendered = toml::to_string(&complete)
        .map_err(|error| format!("example {} cannot render: {error}", fence.id))?;
    let config: ScalewayConfig = toml::from_str(&rendered).map_err(|error| {
        format!(
            "example {} is not a valid [scaleway] table: {error}",
            fence.id
        )
    })?;
    config
        .as_request()
        .map_err(|error| format!("example {} is invalid: {error}", fence.id))?;
    Ok(true)
}

/// Checks the documented root-level TOML examples against the production types
/// that read them.
///
/// Root-level examples carry no table, so each is checked against the
/// production type that reads it, merged over that type's documented defaults
/// as the loader does.
///
/// # Errors
///
/// Returns a description when an example is absent, cannot be parsed, or does
/// not produce the typed value the guide documents.
pub(crate) fn check_root_level_toml_examples(examples: &[Fence]) -> Result<(), String> {
    let size = example(examples, "users-guide-init-size")?;
    let size_layer = parse_typed_example(size)?;
    let mut size_composer = ortho_config::MergeComposer::new();
    size_composer.push_defaults(serde_json::json!({
        "volume_size_gb": 20,
        "volume_tier": "sbs_5k",
    }));
    size_composer.push_file(size_layer, None);
    let init = InitConfig::merge_from_layers(size_composer.layers()).map_err(|error| {
        format!(
            "example {} should merge over the defaults: {error}",
            size.id
        )
    })?;
    if init.volume_size_gb != 50 {
        return Err(format!(
            "example {} should request 50 GB, not {}",
            size.id, init.volume_size_gb
        ));
    }
    init.validate()
        .map_err(|error| format!("example {} is invalid: {error}", size.id))?;

    let known_hosts = example(examples, "ssh-known-hosts-quoted-path")?;
    let layer = parse_typed_example(known_hosts)?;
    let mut composer = ortho_config::MergeComposer::new();
    composer.push_defaults(serde_json::json!({
        "rsync_bin": "rsync",
        "ssh_bin": "ssh",
        "ssh_user": "root",
        "remote_path": DEFAULT_REMOTE_PATH,
        "ssh_batch_mode": true,
        "ssh_strict_host_key_checking": false,
        "ssh_known_hosts_file": "/dev/null",
        "volume_mount_path": DEFAULT_VOLUME_MOUNT_PATH,
        "route_build_caches": true,
        "create_cache_directories": true,
    }));
    composer.push_file(layer, None);
    let sync = SyncConfig::merge_from_layers(composer.layers())
        .map_err(|error| format!("example {} should merge: {error}", known_hosts.id))?;
    if sync.ssh_known_hosts_file != "\"/home/me/known hosts/mriya_known_hosts\"" {
        return Err(format!(
            "example {} should keep the inner quotes OpenSSH needs, not {:?}",
            known_hosts.id, sync.ssh_known_hosts_file
        ));
    }
    Ok(())
}

/// Returns the example with `id`, failing when it is absent.
fn example<'a>(examples: &'a [Fence], id: &str) -> Result<&'a Fence, String> {
    examples
        .iter()
        .find(|fence| fence.id == id)
        .ok_or_else(|| format!("the guide should carry example {id}"))
}

/// Parses one root-level example as the JSON layer the loader receives.
fn parse_typed_example(fence: &Fence) -> Result<serde_json::Value, String> {
    ortho_config::toml::from_str(&fence.body)
        .map_err(|error| format!("example {} is not TOML: {error}", fence.id))
}
