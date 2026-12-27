//! Production expiry sweep for `mriya-janitor`.
//!
//! Unlike the test-run `scw` janitor, this mode talks to the Scaleway HTTP API
//! directly, scopes every listing to explicitly configured projects and zones,
//! and delegates deletion to the shared ownership-aware cleanup routine.

use super::JanitorError;
use crate::{
    config::ScalewayConfig,
    scaleway::{ExpirySweepReport, ExpirySweepScope, ScalewayBackend, sweep_expired_runs},
};

/// Configuration for the production expiry sweep.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProductionJanitorConfig {
    /// Project every listing is scoped to.
    pub project_id: String,
    /// Zones the sweep may inspect.
    pub zones: Vec<String>,
    /// Scaleway API secret key used for authentication.
    pub secret_key: String,
}

impl ProductionJanitorConfig {
    /// Validates and trims the production sweep configuration.
    ///
    /// # Errors
    ///
    /// Returns [`JanitorError::InvalidConfig`] when the project, secret key,
    /// or zones are missing.
    pub fn new<Z>(
        project_id: impl AsRef<str>,
        zones: impl IntoIterator<Item = Z>,
        secret_key: impl AsRef<str>,
    ) -> Result<Self, JanitorError>
    where
        Z: AsRef<str>,
    {
        let trimmed_project_id = require_field(project_id.as_ref(), "project_id")?;
        let trimmed_secret_key = require_field(secret_key.as_ref(), "secret_key")?;
        let normalized_zones = normalize_zones(zones)?;
        Ok(Self {
            project_id: trimmed_project_id,
            zones: normalized_zones,
            secret_key: trimmed_secret_key,
        })
    }

    /// Builds the Scaleway backend used for the production sweep.
    fn backend(&self) -> Result<ScalewayBackend, JanitorError> {
        let Some(default_zone) = self.zones.first().cloned() else {
            return Err(JanitorError::InvalidConfig {
                field: String::from("zones"),
            });
        };
        let config = ScalewayConfig {
            access_key: None,
            secret_key: self.secret_key.clone(),
            default_organization_id: None,
            default_project_id: self.project_id.clone(),
            default_zone,
            default_instance_type: String::from("DEV1-S"),
            default_image: String::from("Ubuntu 24.04 Noble Numbat"),
            default_architecture: String::from("x86_64"),
            default_volume_id: None,
            boot_volume_type: None,
            boot_volume_size_gb: None,
            cloud_init_user_data: None,
            cloud_init_user_data_file: None,
        };
        ScalewayBackend::new(config).map_err(|error| JanitorError::Setup {
            message: error.to_string(),
        })
    }

    /// Returns the validated sweep scope.
    fn scope(&self) -> ExpirySweepScope {
        ExpirySweepScope {
            project_id: self.project_id.clone(),
            zones: self.zones.clone(),
        }
    }
}

/// Runs the production expiry sweep against Scaleway.
pub struct ProductionJanitor {
    /// Backend used for provider calls.
    backend: ScalewayBackend,
    /// Explicit project and zone scope.
    scope: ExpirySweepScope,
}

impl ProductionJanitor {
    /// Builds a production janitor from validated configuration.
    ///
    /// # Errors
    ///
    /// Returns [`JanitorError::Setup`] when the backend configuration cannot
    /// be constructed.
    pub fn new(config: &ProductionJanitorConfig) -> Result<Self, JanitorError> {
        Ok(Self {
            backend: config.backend()?,
            scope: config.scope(),
        })
    }

    /// Builds a janitor around an already-constructed backend.
    ///
    /// This exists so tests can point the backend at a loopback provider stub.
    #[must_use]
    pub const fn with_backend(backend: ScalewayBackend, scope: ExpirySweepScope) -> Self {
        Self { backend, scope }
    }

    /// Runs one sweep at `now_epoch_secs`.
    pub async fn sweep(&self, now_epoch_secs: u64) -> ExpirySweepReport {
        sweep_expired_runs(&self.backend, &self.scope, now_epoch_secs).await
    }
}

/// Trims a required field and rejects a blank value.
fn require_field(value: &str, field: &'static str) -> Result<String, JanitorError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(JanitorError::InvalidConfig {
            field: field.to_owned(),
        });
    }
    Ok(trimmed.to_owned())
}

/// Trims each zone, drops blank entries, and rejects an empty list.
fn normalize_zones<Z>(zones: impl IntoIterator<Item = Z>) -> Result<Vec<String>, JanitorError>
where
    Z: AsRef<str>,
{
    let normalized: Vec<String> = zones
        .into_iter()
        .map(|zone| zone.as_ref().trim().to_owned())
        .filter(|zone| !zone.is_empty())
        .collect();
    if normalized.is_empty() {
        return Err(JanitorError::InvalidConfig {
            field: String::from("zones"),
        });
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    //! Unit tests for production janitor configuration validation.

    use super::*;

    /// A complete configuration trims its fields and drops blank zones.
    #[test]
    fn valid_configuration_is_trimmed() {
        let config =
            ProductionJanitorConfig::new(" proj ", [" zone-a ", "", " zone-b "], " secret ")
                .expect("the configuration is valid");

        assert_eq!(config.project_id, "proj");
        assert_eq!(config.zones, vec!["zone-a", "zone-b"]);
        assert_eq!(config.secret_key, "secret");
    }

    /// Missing required fields are reported by name.
    #[test]
    fn missing_fields_are_rejected() {
        assert_eq!(
            ProductionJanitorConfig::new(" ", ["zone"], "secret"),
            Err(JanitorError::InvalidConfig {
                field: String::from("project_id"),
            })
        );
        assert_eq!(
            ProductionJanitorConfig::new("proj", ["zone"], " "),
            Err(JanitorError::InvalidConfig {
                field: String::from("secret_key"),
            })
        );
        assert_eq!(
            ProductionJanitorConfig::new("proj", [" ", ""], "secret"),
            Err(JanitorError::InvalidConfig {
                field: String::from("zones"),
            })
        );
    }

    /// The scope names only the configured project and zones.
    #[test]
    fn scope_matches_configuration() {
        let config = ProductionJanitorConfig::new("proj", ["zone-a", "zone-b"], "secret")
            .expect("the configuration is valid");

        let scope = config.scope();

        assert_eq!(scope.project_id, "proj");
        assert_eq!(scope.zones, vec!["zone-a", "zone-b"]);
    }
}
