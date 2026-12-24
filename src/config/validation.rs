//! Field metadata and the required-field check.

use super::ConfigError;

/// Metadata for a configuration field, used to generate actionable error messages.
pub(super) struct FieldMetadata {
    /// Phrase naming the setting in the error message.
    description: &'static str,
    /// Environment variable the message tells the user to set.
    env_var: &'static str,
    /// TOML key the message tells the user to add.
    toml_key: &'static str,
}

impl FieldMetadata {
    /// Bundles the three strings that make up a missing-field message.
    ///
    /// For example, the metadata for the secret key describes it as the
    /// "Scaleway API secret key" and names `SCW_SECRET_KEY` and the
    /// `secret_key` TOML key. A later `MissingField` message therefore names
    /// the environment variable and tells the user to add `secret_key` to
    /// `mriya.toml`.
    pub(super) const fn new(
        description: &'static str,
        env_var: &'static str,
        toml_key: &'static str,
    ) -> Self {
        Self {
            description,
            env_var,
            toml_key,
        }
    }
}

/// Fails with `MissingField`, using `metadata` for the message, when `value`
/// is empty or only whitespace.
///
/// For example, `" eu-west-1 "` passes while `"  "` reports the field's
/// description together with its environment variable and TOML key.
pub(super) fn require_field(value: &str, metadata: &FieldMetadata) -> Result<(), ConfigError> {
    if value.trim().is_empty() {
        return Err(ConfigError::MissingField(format!(
            "missing {}: set {} or add {} to mriya.toml",
            metadata.description, metadata.env_var, metadata.toml_key
        )));
    }
    Ok(())
}
