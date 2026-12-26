//! Configuration for a janitor sweep.

use super::{JanitorError, TEST_RUN_TAG_PREFIX};

/// Configuration for a janitor sweep.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JanitorConfig {
    /// Project id to scope resource discovery.
    pub project_id: String,
    /// Test run identifier used to build the tag.
    pub test_run_id: String,
    /// Path to the `scw` CLI binary.
    pub scw_bin: String,
    /// A retained volume the sweep must never delete, such as the cache volume
    /// the campaign reuses across attempts.
    pub excluded_volume_id: Option<String>,
}

impl JanitorConfig {
    /// Trims a required field and rejects blank values.
    ///
    /// # Errors
    ///
    /// Returns [`JanitorError::InvalidConfig`] when any required field is blank.
    fn require_non_blank(value: &str, field: &'static str) -> Result<String, JanitorError> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(JanitorError::InvalidConfig {
                field: field.to_owned(),
            });
        }
        Ok(trimmed.to_owned())
    }

    /// Constructs a config, trimming whitespace.
    ///
    /// # Parameters
    ///
    /// - `project_id`: Scaleway project identifier; must not be blank.
    /// - `test_run_id`: test-run identifier embedded in the sweep tag; must not be blank.
    /// - `scw_bin`: path or name of the Scaleway CLI executable; must not be blank.
    ///
    /// # Returns
    ///
    /// A config with trimmed values and no excluded volume.
    ///
    /// # Errors
    ///
    /// Returns [`JanitorError::InvalidConfig`] when any required field is blank.
    pub fn new(
        project_id: impl Into<String>,
        test_run_id: impl Into<String>,
        scw_bin: impl Into<String>,
    ) -> Result<Self, JanitorError> {
        let raw_project_id = project_id.into();
        let raw_test_run_id = test_run_id.into();
        let raw_scw_bin = scw_bin.into();

        let trimmed_project_id = Self::require_non_blank(&raw_project_id, "project_id")?;
        let trimmed_test_run_id = Self::require_non_blank(&raw_test_run_id, "test_run_id")?;
        let trimmed_scw_bin = Self::require_non_blank(&raw_scw_bin, "scw_bin")?;
        Ok(Self {
            project_id: trimmed_project_id,
            test_run_id: trimmed_test_run_id,
            scw_bin: trimmed_scw_bin,
            excluded_volume_id: None,
        })
    }

    /// Protects `volume_id` from every sweep.
    ///
    /// A blank `volume_id` clears any existing exclusion rather than leaving
    /// the previous value in place.
    ///
    /// # Parameters
    ///
    /// - `volume_id`: volume ID to exclude; whitespace surrounding the ID is trimmed and a blank
    ///   value removes the exclusion.
    ///
    /// # Returns
    ///
    /// The config with the exclusion replaced, or cleared for a blank value.
    #[must_use]
    pub fn with_excluded_volume(mut self, volume_id: impl Into<String>) -> Self {
        let trimmed = volume_id.into().trim().to_owned();
        self.excluded_volume_id = (!trimmed.is_empty()).then_some(trimmed);
        self
    }

    /// Returns the full tag used for this test run.
    ///
    /// # Returns
    ///
    /// The test-run tag formed by prefixing `test_run_id`.
    #[must_use]
    pub fn test_run_tag(&self) -> String { format!("{TEST_RUN_TAG_PREFIX}{}", self.test_run_id) }
}
