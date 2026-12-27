//! Scaleway backend implementation of the instance lifecycle.

mod api_error;
mod backend_impl;
mod boot_volume_mismatch;
mod cleanup;
mod cleanup_support;
mod cleanup_volumes;
mod create_flow;
mod error;
mod expiry_sweep;
mod image_storage_details;
mod inventory;
mod lifecycle;
mod ports;
mod run_identity;
mod tagging;
mod types;
mod unreadable_create;
mod volume;
mod volume_type;
mod work_deadline;

use std::time::Duration;

use backend_impl::{PROVIDER_NAME, may_have_created};
pub use expiry_sweep::{ExpirySweepReport, ExpirySweepScope, sweep_expired_runs};
pub use run_identity::{
    EXPIRY_SWEEP_GRACE,
    PRODUCTION_EXPIRY_TAG_PREFIX,
    PRODUCTION_RUN_TAG_PREFIX,
    ParsedRunIdentity,
    RunIdentity,
    RunIdentityError,
    TagRejection,
    parse_expiry_tag,
    parse_production_tags,
};

use crate::{
    backend::{InstanceHandle, InstanceRequest},
    config::ScalewayConfig,
    janitor::TEST_RUN_ID_ENV,
    run_control::RunControl,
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
    /// Production run identity and expiry tags applied to created resources.
    run_identity: Option<RunIdentity>,
    /// Optional shared run control for inventory recording and cancellation.
    control: Option<RunControl>,
    /// Whether provider requests are bounded by the work budget.
    ///
    /// Cleanup runs on a clone with this disabled so a stopped or expired run
    /// budget cannot cut short teardown; the cleanup routine has its own
    /// deadline.
    enforce_work_deadline: bool,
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
            config,
            test_run_id,
            ssh_port: DEFAULT_SSH_PORT,
            poll_interval: POLL_INTERVAL,
            wait_timeout: WAIT_TIMEOUT,
            http_client: lifecycle::default_http_client(),
            lifecycle_sink: None,
            run_identity: None,
            control: None,
            enforce_work_deadline: true,
        })
    }

    /// Installs an explicit production run identity.
    #[must_use]
    pub fn with_run_identity(mut self, identity: RunIdentity) -> Self {
        self.run_identity = Some(identity);
        self
    }

    /// Installs a shared run control for inventory recording and cancellation.
    #[must_use]
    pub fn with_run_control(mut self, control: RunControl) -> Self {
        self.control = Some(control);
        self
    }

    /// Returns the production run identity, when one is installed.
    #[must_use]
    pub const fn run_identity(&self) -> Option<&RunIdentity> { self.run_identity.as_ref() }

    /// Returns the installed run control, when there is one.
    #[must_use]
    pub const fn run_control(&self) -> Option<&RunControl> { self.control.as_ref() }

    /// Records a provider resource identifier on the shared run control.
    fn record_resource(&self, kind: &str, id: &str) {
        if let Some(control) = self.control.as_ref() {
            control.record_resource(kind, id);
        }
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

    /// Replaces the Instances and Block Storage API base URLs.
    ///
    /// Intended for tests and compatible endpoints; production leaves the
    /// documented Scaleway defaults in place.
    #[must_use]
    pub fn with_api_bases(
        mut self,
        instance_api_base: impl Into<String>,
        block_api_base: impl Into<String>,
    ) -> Self {
        self.instance_api_base = instance_api_base.into();
        self.block_api_base = block_api_base.into();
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
                self.record_resource("instance", &server.id);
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
