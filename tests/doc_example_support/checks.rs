//! Checks documented examples against the production configuration types.

use mriya::{InitConfig, ScalewayConfig, volume::MIN_VOLUME_SIZE_GB};

use crate::loader::Fence;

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
