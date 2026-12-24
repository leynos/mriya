//! Configuration loading and validation errors.

use thiserror::Error;

/// Errors raised during configuration loading and validation.
#[derive(Debug, Error, Eq, PartialEq)]
pub enum ConfigError {
    /// Indicates a required configuration field is empty or missing.
    #[error("missing configuration field: {0}")]
    MissingField(String),
    /// Surfaces errors from the `ortho-config` loader.
    #[error("configuration parsing failed: {0}")]
    Parse(String),
    /// Raised when cloud-init user-data configuration is invalid.
    #[error("{0}")]
    CloudInit(String),
    /// Raised when reading cloud-init user-data from a file fails.
    #[error("failed to read cloud-init user-data file {path}: {message}")]
    CloudInitFileRead {
        /// Path to the user-data file.
        path: String,
        /// Underlying read error message.
        message: String,
    },
}

impl From<ortho_config::OrthoError> for ConfigError {
    fn from(value: ortho_config::OrthoError) -> Self { Self::Parse(value.to_string()) }
}
