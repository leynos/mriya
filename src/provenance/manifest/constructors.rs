//! Constructors and setters for the versioned run manifest.
//!
//! The schema types live in the parent module; these methods keep the
//! document's creation and mutation rules together and read no ambient time.

use super::{
    ManifestMode,
    OutcomeRecord,
    RUN_MANIFEST_SCHEMA,
    RequestRecord,
    RunManifest,
    RunStatus,
};

impl RunManifest {
    /// Creates a manifest with a supplied creation timestamp.
    ///
    /// The timestamp is supplied rather than read from the wall clock, so the
    /// document type never depends on ambient time. Production callers pass a
    /// clock reading; tests pass a fixed value they can assert exactly.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::provenance::{ManifestMode, RequestRecord, RunManifest, RunStatus};
    ///
    /// let request = RequestRecord {
    ///     image_label: String::from("ubuntu"),
    ///     instance_type: String::from("DEV1-S"),
    ///     zone: String::from("fr-par-1"),
    ///     architecture: String::from("x86_64"),
    ///     cache_volume_id: None,
    ///     boot_volume_type: None,
    ///     boot_volume_size_gb: None,
    ///     cloud_init_requested: false,
    ///     run_id: None,
    ///     expires_at_unix_seconds: None,
    /// };
    /// let manifest = RunManifest::new_at(
    ///     "run-1",
    ///     ManifestMode::Run,
    ///     request,
    ///     String::from("2026-01-01T00:00:00Z"),
    /// );
    /// assert_eq!(manifest.outcome.status, RunStatus::Incomplete);
    /// assert_eq!(manifest.created_at, "2026-01-01T00:00:00Z");
    /// ```
    #[must_use]
    pub fn new_at(
        run_id: impl Into<String>,
        mode: ManifestMode,
        request: RequestRecord,
        created_at: String,
    ) -> Self {
        let mut manifest = Self::new_partial(run_id, mode, created_at);
        manifest.request = Some(request);
        manifest
    }

    /// Creates a partial manifest before a request has been built.
    ///
    /// A command records an early setup failure, such as an unreadable
    /// configuration or an invalid lifetime, before any instance request
    /// exists. Every other section is absent and the submitted-request section
    /// stays `null` until [`RunManifest::set_request`] fills it in.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::provenance::{ManifestMode, RunManifest};
    ///
    /// let manifest = RunManifest::new_partial(
    ///     "run-1",
    ///     ManifestMode::Run,
    ///     String::from("2026-01-01T00:00:00Z"),
    /// );
    /// assert!(manifest.request.is_none());
    /// ```
    #[must_use]
    pub fn new_partial(run_id: impl Into<String>, mode: ManifestMode, created_at: String) -> Self {
        Self {
            schema: RUN_MANIFEST_SCHEMA,
            run_id: run_id.into(),
            mode,
            created_at,
            mriya_version: String::from(env!("CARGO_PKG_VERSION")),
            instance_created_at: None,
            ready_at: None,
            synced_at: None,
            finished_at: None,
            request: None,
            sources: Vec::new(),
            instance: None,
            host: None,
            cache: None,
            cloud_init: None,
            invocations: Vec::new(),
            outcome: OutcomeRecord {
                status: RunStatus::Incomplete,
                exit_code: None,
                message: None,
            },
            teardown: None,
        }
    }

    /// Records the submitted request once it has been built.
    pub fn set_request(&mut self, request: RequestRecord) { self.request = Some(request); }

    /// Records the instant the provider reported the instance created.
    pub fn set_instance_created_at(&mut self, at: String) { self.instance_created_at = Some(at); }

    /// Records the instant the instance reported ready.
    pub fn set_ready_at(&mut self, at: String) { self.ready_at = Some(at); }

    /// Records the instant the staged source finished transferring.
    pub fn set_synced_at(&mut self, at: String) { self.synced_at = Some(at); }

    /// Records the final outcome at a supplied completion timestamp.
    ///
    /// Like [`RunManifest::new_at`], the timestamp is supplied so the document
    /// never reads ambient time.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::provenance::{OutcomeRecord, RunStatus};
    /// # use mriya::provenance::{ManifestMode, RequestRecord, RunManifest};
    /// # let request = RequestRecord {
    /// #     image_label: String::from("ubuntu"),
    /// #     instance_type: String::from("DEV1-S"),
    /// #     zone: String::from("fr-par-1"),
    /// #     architecture: String::from("x86_64"),
    /// #     cache_volume_id: None,
    /// #     boot_volume_type: None,
    /// #     boot_volume_size_gb: None,
    /// #     cloud_init_requested: false,
    /// #     run_id: None,
    /// #     expires_at_unix_seconds: None,
    /// # };
    /// let mut manifest = RunManifest::new_at(
    ///     "run-1",
    ///     ManifestMode::Run,
    ///     request,
    ///     String::from("2026-01-01T00:00:00Z"),
    /// );
    /// manifest.set_outcome_at(
    ///     OutcomeRecord::new(RunStatus::Completed, Some(0), None),
    ///     String::from("2026-01-01T00:00:05Z"),
    /// );
    /// assert_eq!(
    ///     manifest.finished_at.as_deref(),
    ///     Some("2026-01-01T00:00:05Z")
    /// );
    /// ```
    pub fn set_outcome_at(&mut self, outcome: OutcomeRecord, finished_at: String) {
        self.outcome = outcome;
        self.finished_at = Some(finished_at);
    }
}
