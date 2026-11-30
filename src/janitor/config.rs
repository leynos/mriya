//! Janitor configuration and its constructor validation.
//!
//! The two modes have different required inputs: a test-run sweep needs a run
//! identifier, while an expired sweep does not. Keeping both constructors here
//! makes that difference explicit.

use super::{JanitorError, TEST_RUN_TAG_PREFIX};

/// Configuration for a janitor sweep.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JanitorConfig {
    /// Project id to scope resource discovery.
    pub project_id: String,
    /// Test run identifier used to build the tag, in test-run mode.
    pub test_run_id: Option<String>,
    /// Path to the `scw` CLI binary.
    pub scw_bin: String,
    /// A retained volume the sweep must never delete, such as the cache volume
    /// the campaign reuses across attempts.
    pub excluded_volume_id: Option<String>,
    /// Whether to sweep instances whose expiry tag has passed.
    pub expired: bool,
    /// Whether to report what an expired sweep would do without deleting.
    pub dry_run: bool,
    /// Injected clock for an expired sweep, so tests need no real time.
    pub now_unix_seconds: Option<u64>,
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
            test_run_id: Some(trimmed_test_run_id),
            scw_bin: trimmed_scw_bin,
            excluded_volume_id: None,
            expired: false,
            dry_run: false,
            now_unix_seconds: None,
        })
    }

    /// Constructs an expired-instance sweep configuration.
    ///
    /// # Errors
    ///
    /// Returns [`JanitorError::InvalidConfig`] when the project id or binary
    /// is blank.
    pub fn expired(
        project_id: impl Into<String>,
        scw_bin: impl Into<String>,
    ) -> Result<Self, JanitorError> {
        let raw_project_id = project_id.into();
        let raw_scw_bin = scw_bin.into();
        Ok(Self {
            project_id: Self::require_non_blank(&raw_project_id, "project_id")?,
            test_run_id: None,
            scw_bin: Self::require_non_blank(&raw_scw_bin, "scw_bin")?,
            excluded_volume_id: None,
            expired: true,
            dry_run: false,
            now_unix_seconds: None,
        })
    }

    /// Protects `volume_id` from every sweep.
    #[must_use]
    pub fn with_excluded_volume(mut self, volume_id: impl Into<String>) -> Self {
        let trimmed = volume_id.into().trim().to_owned();
        self.excluded_volume_id = (!trimmed.is_empty()).then_some(trimmed);
        self
    }

    /// Sets whether the sweep only reports what it would delete.
    #[must_use]
    pub const fn with_dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = dry_run;
        self
    }

    /// Fixes the clock an expired sweep compares against.
    #[must_use]
    pub const fn with_now_unix_seconds(mut self, now_unix_seconds: u64) -> Self {
        self.now_unix_seconds = Some(now_unix_seconds);
        self
    }

    /// Returns the full tag used for this test run.
    #[must_use]
    pub fn test_run_tag(&self) -> String {
        format!(
            "{TEST_RUN_TAG_PREFIX}{}",
            self.test_run_id.as_deref().unwrap_or_default()
        )
    }
}
