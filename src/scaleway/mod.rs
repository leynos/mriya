//! Scaleway backend implementation of the instance lifecycle.

mod api_error;
mod backend_impl;
mod boot_volume_mismatch;
mod cleanup;
mod cleanup_support;
mod cleanup_volumes;
mod create_flow;
mod error;
mod iam_keys;
mod image_storage_details;
mod inventory;
mod lifecycle;
mod ports;
mod types;
mod unreadable_create;
mod volume;
mod volume_type;

use std::time::Duration;

use backend_impl::{PROVIDER_NAME, may_have_created};

use crate::{
    backend::{InstanceHandle, InstanceRequest},
    config::ScalewayConfig,
    janitor::{TEST_RUN_ID_ENV, TEST_RUN_TAG_PREFIX},
};

/// Port assumed for SSH readiness probes and the returned networking details.
const DEFAULT_SSH_PORT: u16 = 22;
/// Pause between provider polls and SSH connection attempts.
const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Overall budget for each readiness or teardown wait (five minutes).
const WAIT_TIMEOUT: Duration = Duration::from_secs(300);

pub use error::{BootVolumeMismatchDetails, ImageStorageIncompatibleDetails, ScalewayBackendError};
pub use inventory::ResourceInventory;
pub use unreadable_create::UnreadableCreateResponseDetails;
pub(crate) use volume_type::{describe_image_storage, parse_volume_type, provider_id};

/// Backend that provisions instances through the Scaleway Instances API.
#[derive(Clone)]
pub struct ScalewayBackend {
    /// Base URL for the Instances API calls made through the lifecycle HTTP
    /// boundary. Overridable within the crate so tests can target a loopback
    /// server.
    instance_api_base: String,
    /// Base URL for the Block Storage API, used to read an SBS root volume's
    /// size. Overridable within the crate for the same reason.
    block_api_base: String,
    /// Base URL for the IAM API, used to list the project's SSH keys before
    /// allocation. Overridable within the crate for the same reason.
    iam_api_base: String,
    /// Validated configuration; supplies the secret key and default request
    /// values.
    config: ScalewayConfig,
    /// Identifier added as a tag to created resources so a test run can find
    /// and clean up its own leftovers.
    test_run_id: Option<String>,
    /// Port reported in networking details and probed for SSH readiness.
    ssh_port: u16,
    /// Delay between polls while waiting for readiness or deletion.
    poll_interval: Duration,
    /// HTTP client shared by every direct Scaleway API request.
    ///
    /// Injected at construction so tests and future adapters can substitute a
    /// client without reaching for a process-global static.
    http_client: reqwest::Client,
    /// Deadline applied to each wait before a timeout error is returned.
    wait_timeout: Duration,
    /// Optional benchmark sink that receives the identifiers of the resources
    /// this backend creates and tears down.
    ///
    /// `None` on every ordinary run. The sink is constructor-injected rather
    /// than added to the `Backend` port because only a benchmark needs it, and
    /// a port that returned provider identifiers would force every future
    /// adapter to invent them.
    lifecycle_sink: Option<crate::bench::lifecycle::SharedLifecycleSink>,
}

impl ScalewayBackend {
    /// Constructs a new backend from configuration.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::Config`] when the provided configuration
    /// fails validation.
    pub fn new(config: ScalewayConfig) -> Result<Self, ScalewayBackendError> {
        Self::new_with_env(config, &mockable::DefaultEnv)
    }

    /// Constructs a new backend, reading the test run ID from `env`.
    ///
    /// This is [`ScalewayBackend::new`] with an injectable environment: the
    /// [`TEST_RUN_ID_ENV`] variable is looked up through `env` rather than the
    /// process environment.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::Config`] when the provided configuration
    /// fails validation.
    pub fn new_with_env(
        config: ScalewayConfig,
        env: &impl mockable::Env,
    ) -> Result<Self, ScalewayBackendError> {
        Self::new_with_test_run_id(config, env.string(TEST_RUN_ID_ENV))
    }

    /// Constructs a new backend with an explicit test run ID.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::Config`] when the provided configuration
    /// fails validation.
    pub fn new_with_test_run_id(
        config: ScalewayConfig,
        test_run_id: Option<String>,
    ) -> Result<Self, ScalewayBackendError> {
        config.validate()?;
        Ok(Self {
            instance_api_base: lifecycle::SCALEWAY_INSTANCE_API_BASE.to_owned(),
            block_api_base: lifecycle::SCALEWAY_BLOCK_API_BASE.to_owned(),
            iam_api_base: lifecycle::SCALEWAY_IAM_API_BASE.to_owned(),
            config,
            test_run_id,
            ssh_port: DEFAULT_SSH_PORT,
            poll_interval: POLL_INTERVAL,
            wait_timeout: WAIT_TIMEOUT,
            http_client: lifecycle::default_http_client(),
            lifecycle_sink: None,
        })
    }

    /// Attaches a benchmark lifecycle sink.
    ///
    /// The sink receives the identifier of every resource this backend creates
    /// and the outcome of every teardown. Nothing reads back from it, so an
    /// attached sink cannot change what the backend does.
    ///
    /// # Parameters
    ///
    /// - `sink`: the shared sink to notify. Cloned backends share it, so every clone reports to the
    ///   same collector.
    ///
    /// # Returns
    ///
    /// This backend with the sink attached.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let sink = Arc::new(RecordingSink::default());
    /// let backend = ScalewayBackend::new(config)?.with_lifecycle_sink(sink);
    /// ```
    #[must_use]
    pub fn with_lifecycle_sink(
        mut self,
        sink: crate::bench::lifecycle::SharedLifecycleSink,
    ) -> Self {
        self.lifecycle_sink = Some(sink);
        self
    }

    /// Replaces the HTTP client used for direct Scaleway API requests.
    ///
    /// # Parameters
    ///
    /// - `client`: the client every later request through this backend uses.
    ///
    /// # Returns
    ///
    /// This backend with the client attached.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let backend = ScalewayBackend::new(config)?.with_http_client(reqwest::Client::new());
    /// ```
    #[must_use]
    pub fn with_http_client(mut self, client: reqwest::Client) -> Self {
        self.http_client = client;
        self
    }

    /// Reports an event to the configured sink, if any.
    fn notify_lifecycle(&self, event: &crate::bench::lifecycle::LifecycleEvent) {
        crate::bench::lifecycle::notify(self.lifecycle_sink.as_ref(), event);
    }

    /// Reports an allocation whose outcome could not be settled.
    fn report_allocation_uncertain(&self, scope: &crate::ownership::AllocationScope, detail: &str) {
        self.notify_lifecycle(
            &crate::bench::lifecycle::LifecycleEvent::AllocationUncertain {
                provider: String::from(backend_impl::PROVIDER_NAME),
                location: scope.zone.clone(),
                reason: detail.to_owned(),
                resource_id: None,
            },
        );
    }

    /// Builds an instance request using the backend's defaults.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::Config`] when configuration validation
    /// fails.
    pub fn default_request(&self) -> Result<InstanceRequest, ScalewayBackendError> {
        self.default_request_with_env(&mockable::DefaultEnv)
    }

    /// Builds an instance request using the backend's defaults, reading `HOME`
    /// for a `~/` cloud-init file path through `env`.
    ///
    /// This is [`ScalewayBackend::default_request`] with an injectable
    /// environment, so a caller or test can resolve a tilde path without
    /// reading the process environment.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::Config`] when configuration validation
    /// fails.
    pub fn default_request_with_env(
        &self,
        env: &impl mockable::Env,
    ) -> Result<InstanceRequest, ScalewayBackendError> {
        self.config
            .as_request_with_env(env)
            .map_err(ScalewayBackendError::from)
    }

    /// Rejects a cache volume that is the instance's root volume.
    ///
    /// IDs are compared after trimming whitespace. Attaching the root volume
    /// again as the cache volume would corrupt the volume map, so the request
    /// fails with `VolumeAttachmentFailed` instead.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // Padding around the identifier is ignored when comparing.
    /// let err =
    ///     ScalewayBackend::validate_cache_volume_id(" vol-1 ", "vol-1", &handle).unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::VolumeAttachmentFailed { .. }));
    ///
    /// // Two different volumes pass, so the PATCH may proceed.
    /// ScalewayBackend::validate_cache_volume_id("vol-cache", "vol-1", &handle)?;
    /// ```
    fn validate_cache_volume_id(
        cache_volume_id: &str,
        root_volume_id: &str,
        handle: &InstanceHandle,
    ) -> Result<(), ScalewayBackendError> {
        if cache_volume_id.trim() == root_volume_id.trim() {
            return Err(ScalewayBackendError::VolumeAttachmentFailed {
                volume_id: cache_volume_id.trim().to_owned(),
                instance_id: handle.id.clone(),
                // No request was made: the identifier was refused locally.
                status: 0,
                message: String::from("refuse to attach root volume as cache volume"),
            });
        }

        Ok(())
    }

    /// Builds the `mriya`/`kind` base plus the optional correlation tags.
    ///
    /// A trimmed, non-blank test-run tag is appended first, followed by a
    /// trimmed, non-blank allocation tag. The allocation tag rides on every
    /// resource the run creates so an interrupted create can be reconciled by
    /// tag.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A blank identifier adds nothing; a real one is appended after a trim.
    /// assert_eq!(
    ///     ScalewayBackend::build_tags("ephemeral", None, None),
    ///     ["mriya", "ephemeral"]
    /// );
    /// assert_eq!(
    ///     ScalewayBackend::build_tags("ephemeral", Some(" abc "), Some(" mriya-alloc-1 ")),
    ///     ["mriya", "ephemeral", "mriya-test-run-abc", "mriya-alloc-1"]
    /// );
    /// ```
    fn build_tags(
        kind: &str,
        test_run_id: Option<&str>,
        allocation_tag: Option<&str>,
    ) -> Vec<String> {
        let mut tags = vec![String::from("mriya"), kind.to_owned()];
        Self::push_trimmed_tag(&mut tags, test_run_id, TEST_RUN_TAG_PREFIX);
        // The allocation tag is the durable correlation an interrupted create
        // is reconciled by, so it must travel on every resource the run makes.
        Self::push_trimmed_tag(&mut tags, allocation_tag, "");
        tags
    }

    /// Appends `value`, trimmed, to `tags` with `prefix`, when non-blank.
    fn push_trimmed_tag(tags: &mut Vec<String>, value: Option<&str>, prefix: &str) {
        if let Some(trimmed) = value
            .map(str::trim)
            .filter(|candidate| !candidate.is_empty())
        {
            tags.push(format!("{prefix}{trimmed}"));
        }
    }

    /// Tags applied to created instances: `mriya`, `ephemeral`, the optional
    /// test-run tag, and then the allocation tag.
    ///
    /// The allocation tag follows the optional test-run tag, matching
    /// [`ScalewayBackend::build_tags`].
    ///
    /// # Examples
    ///
    /// ```ignore
    /// assert_eq!(
    ///     ScalewayBackend::instance_tags(Some("run-1"), Some("mriya-alloc-1")),
    ///     ["mriya", "ephemeral", "mriya-test-run-run-1", "mriya-alloc-1"]
    /// );
    /// ```
    pub(in crate::scaleway) fn instance_tags(
        test_run_id: Option<&str>,
        allocation_tag: Option<&str>,
    ) -> Vec<String> {
        Self::build_tags("ephemeral", test_run_id, allocation_tag)
    }

    /// Tags applied to created cache volumes: `mriya`, `cache`, the optional
    /// test-run tag, and then the allocation tag.
    ///
    /// The allocation tag follows the optional test-run tag, matching
    /// [`ScalewayBackend::build_tags`].
    ///
    /// # Examples
    ///
    /// ```ignore
    /// assert_eq!(
    ///     ScalewayBackend::volume_tags(Some("run-1"), Some("mriya-alloc-1")),
    ///     ["mriya", "cache", "mriya-test-run-run-1", "mriya-alloc-1"]
    /// );
    /// ```
    pub(in crate::scaleway) fn volume_tags(
        test_run_id: Option<&str>,
        allocation_tag: Option<&str>,
    ) -> Vec<String> {
        Self::build_tags("cache", test_run_id, allocation_tag)
    }

    /// Creates a stopped instance and reports the outcome to the sink.
    ///
    /// The provider's create call is the point at which a resource may begin
    /// to bill. A response that cannot be read or parsed therefore reports an
    /// uncertain allocation even though the call returned an error, because
    /// the request may well have been applied.
    async fn create_instance_stopped_observed(
        &self,
        request: &InstanceRequest,
        resolved: &lifecycle::ResolvedBoot,
        ledger: &crate::ownership::ResourceLedger,
    ) -> Result<lifecycle::CreatedServer, ScalewayBackendError> {
        use crate::bench::lifecycle::LifecycleEvent;

        match self
            .create_instance_stopped(request, resolved, ledger)
            .await
        {
            Ok(server) => {
                self.notify_lifecycle(&LifecycleEvent::ResourceCreated {
                    provider: String::from(PROVIDER_NAME),
                    resource_id: server.id.clone(),
                    location: request.zone.clone(),
                    product: request.instance_type.clone(),
                });
                Ok(server)
            }
            Err(err) => {
                if may_have_created(&err) {
                    self.notify_lifecycle(&LifecycleEvent::AllocationUncertain {
                        provider: String::from(PROVIDER_NAME),
                        location: request.zone.clone(),
                        reason: err.to_string(),
                        resource_id: None,
                    });
                }
                Err(err)
            }
        }
    }
}

#[cfg(test)]
#[path = "backend_tests.rs"]
mod tests;
