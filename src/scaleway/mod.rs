//! Scaleway backend implementation of the instance lifecycle.
//!
//! Creation records every confirmed allocation in the run's ownership ledger.
//! Cleanup works from that ledger: it shuts the server down, detaches the
//! volumes mriya must preserve, deletes the server, then deletes the owned
//! volumes and public IPs through the API that owns each one, verifying every
//! postcondition by an identity-checked listing.

mod cleanup;
mod cleanup_support;
mod cleanup_volumes;
mod error;
mod inventory;
mod lifecycle;
mod request;
mod types;
mod volume;

use std::time::Duration;

use scaleway_rs::ScalewayApi;
use types::Zone;

use crate::{
    backend::{Backend, BackendFuture, InstanceHandle, InstanceNetworking, InstanceRequest},
    cleanup::{CleanupFailure, CleanupReport},
    config::ScalewayConfig,
    janitor::TEST_RUN_ID_ENV,
    ownership::{Disposition, PendingCreate, ResourceLedger, ResourceRef},
    scaleway::lifecycle::{CacheAttachment, models::ServerModel, records::record_server_creation},
    volume::{VolumeBackend, VolumeHandle, VolumeRequest},
};

/// Port assumed for SSH readiness probes and the returned networking details.
const DEFAULT_SSH_PORT: u16 = 22;
/// Pause between provider polls and SSH connection attempts.
const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Overall budget for each readiness or teardown wait (five minutes).
const WAIT_TIMEOUT: Duration = Duration::from_secs(300);

pub use error::ScalewayBackendError;
pub use inventory::ResourceInventory;

/// Backend that provisions instances through the Scaleway Instances API.
#[derive(Clone)]
pub struct ScalewayBackend {
    /// SDK client used for image lookups; every other call uses direct HTTP.
    api: ScalewayApi,
    /// Base URL for the Instances API calls made by direct HTTP request.
    /// Overridable within the crate so tests can target a loopback server.
    instance_api_base: String,
    /// Base URL for the Block Storage API calls made by direct HTTP request.
    /// Overridable within the crate so tests can target a loopback server.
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
    /// Deadline applied to each wait before a timeout error is returned.
    wait_timeout: Duration,
    /// Test-only seam that replaces the SDK image lookup, so a lifecycle test
    /// can drive the whole create path against a loopback API.
    #[cfg(test)]
    image_id_override: Option<String>,
}

impl ScalewayBackend {
    /// Classifies API errors that identify the requested instance type.
    /// For example, a matching `resource_id` is sufficient even when the
    /// error's resource is `server`.
    fn is_instance_type_error(
        api_err: &scaleway_rs::ScalewayApiError,
        request: &InstanceRequest,
    ) -> bool {
        matches!(api_err.resource.as_deref(), Some("commercial_type"))
            || api_err
                .resource_id
                .as_deref()
                .is_some_and(|id| id == request.instance_type)
    }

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
            api: ScalewayApi::new(&config.secret_key),
            instance_api_base: lifecycle::SCALEWAY_INSTANCE_API_BASE.to_owned(),
            block_api_base: lifecycle::SCALEWAY_BLOCK_API_BASE.to_owned(),
            config,
            test_run_id,
            ssh_port: DEFAULT_SSH_PORT,
            poll_interval: POLL_INTERVAL,
            wait_timeout: WAIT_TIMEOUT,
            #[cfg(test)]
            image_id_override: None,
        })
    }

    /// Resolves the boot image, honouring the test-only resolver seam.
    ///
    /// The seam exists because the SDK's image lookup hard-codes the
    /// production host. With it unset, this is exactly
    /// [`ScalewayBackend::resolve_image_id`].
    async fn resolve_image_for_create(
        &self,
        request: &InstanceRequest,
    ) -> Result<String, ScalewayBackendError> {
        #[cfg(test)]
        if let Some(image_id) = self.image_id_override.as_deref() {
            return Ok(image_id.to_owned());
        }
        self.resolve_image_id(request).await
    }

    /// Attaches the configured cache volume, recording it as retained.
    ///
    /// Nothing happens without a configured volume. A create response that
    /// omitted the root volume has already caused a refresh, so the root's
    /// identifier and family are always available here.
    async fn attach_cache_if_configured(
        &self,
        request: &InstanceRequest,
        created: CacheTarget<'_>,
        ledger: &ResourceLedger,
    ) -> Result<(), ScalewayBackendError> {
        let CacheTarget { handle, server } = created;
        let Some(volume_id) = request.volume_id.as_deref() else {
            return Ok(());
        };
        let root = server
            .root_volume()
            .ok_or_else(|| ScalewayBackendError::VolumeNotFound {
                volume_id: String::from("0"),
                zone: request.zone.clone(),
            })?;
        let root_volume_id = root.id.clone();
        let root_family = root.storage_family();
        record_server_creation(server, ledger);
        Self::validate_cache_volume_id(volume_id, &root_volume_id, handle)?;
        let family = self
            .record_configured_cache(volume_id, &request.zone, ledger)
            .await?;
        self.attach_volume(
            handle,
            CacheAttachment {
                volume_id,
                root_volume_id: &root_volume_id,
                family,
                root_family,
            },
        )
        .await
    }
}

/// The created server and its handle.
///
/// Grouped because every attachment step needs both, and the server may be
/// a refreshed response rather than the one the create returned.
struct CacheTarget<'a> {
    /// Handle naming the created server.
    handle: &'a InstanceHandle,
    /// Current server response, which knows the root volume.
    server: &'a crate::scaleway::lifecycle::models::ServerModel,
}

/// Clears an in-flight create, keeping the journal unresolved on failure.
fn settle_failed_create(ledger: &ResourceLedger) {
    if ledger.clear_pending_create().is_err() {
        ledger.mark_outcome_unknown();
    }
}

impl ScalewayBackend {
    /// Validates a create and durably records its in-flight intent.
    async fn begin_server_create(
        &self,
        request: &InstanceRequest,
        ledger: &ResourceLedger,
    ) -> Result<String, ScalewayBackendError> {
        request.validate()?;
        ledger
            .persist_initial()
            .map_err(|error| ScalewayBackendError::Journal {
                message: error.message,
            })?;
        // The POST may be applied even if this process dies before the
        // response is recorded, so the in-flight request is durable first.
        ledger
            .mark_pending_create(PendingCreate::Server)
            .map_err(|error| ScalewayBackendError::Journal {
                message: error.message,
            })?;
        let image_id = self.resolve_image_for_create(request).await?;
        ledger.record(
            ResourceRef::image(&image_id, &request.zone),
            Disposition::Borrowed,
        );
        Ok(image_id)
    }

    /// Records a created server, attaches its cache, and powers it on.
    async fn finish_server_create(
        &self,
        request: &InstanceRequest,
        ledger: &ResourceLedger,
        server: ServerModel,
    ) -> Result<InstanceHandle, ScalewayBackendError> {
        record_server_creation(&server, ledger);
        // Drop the in-flight marker; if the journal cannot record that, keep
        // reconciling rather than treat the create as settled.
        settle_failed_create(ledger);

        let handle = InstanceHandle {
            id: server.id.clone(),
            zone: request.zone.clone(),
        };

        // A create response may omit the root volume. Refresh before the cache
        // is attached so the root is recorded as owned, rather than being
        // classified as borrowed at cleanup and preserved.
        let root_refresh = if request.volume_id.is_some() && server.root_volume().is_none() {
            Some(
                self.get_server(&ResourceRef::server(&handle.id, &request.zone))
                    .await?,
            )
        } else {
            None
        };
        let current = root_refresh.as_ref().unwrap_or(&server);
        self.attach_cache_if_configured(
            request,
            CacheTarget {
                handle: &handle,
                server: current,
            },
            ledger,
        )
        .await?;

        let snapshot = current.snapshot();
        self.power_on_if_needed(&Zone::from(request.zone.as_str()), &snapshot)
            .await?;

        // Powering on is when a routed public IP is attached. Recording it now
        // keeps it owned rather than letting cleanup classify it as a borrowed
        // address it must preserve. A refresh failure is not fatal: the server
        // and root volume are already recorded, and the run can continue.
        if let Ok(powered_on) = self
            .get_server(&ResourceRef::server(&handle.id, &request.zone))
            .await
        {
            record_server_creation(&powered_on, ledger);
        }

        Ok(handle)
    }
}

impl Backend for ScalewayBackend {
    type Error = ScalewayBackendError;

    fn create<'a>(
        &'a self,
        request: &'a InstanceRequest,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
        Box::pin(async move {
            let image_id = self.begin_server_create(request, ledger).await?;
            let server = match self
                .create_instance_stopped(request, &image_id, ledger)
                .await
            {
                Ok(server) => server,
                Err(error @ ScalewayBackendError::AllocationOutcomeUnknown { .. }) => {
                    ledger.mark_outcome_unknown();
                    return Err(error);
                }
                Err(error) => {
                    settle_failed_create(ledger);
                    return Err(error);
                }
            };
            self.finish_server_create(request, ledger, server).await
        })
    }

    fn wait_for_ready<'a>(
        &'a self,
        handle: &'a InstanceHandle,
    ) -> BackendFuture<'a, InstanceNetworking, Self::Error> {
        Box::pin(async move {
            let networking = self.wait_for_public_ip(handle).await?;
            self.wait_for_ssh_ready(handle, &networking).await?;
            Ok(networking)
        })
    }

    fn cleanup<'a>(
        &'a self,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, CleanupReport, CleanupFailure> {
        Box::pin(async move { self.cleanup_ledger(ledger).await })
    }
}

impl VolumeBackend for ScalewayBackend {
    fn create_volume<'a>(
        &'a self,
        request: &'a VolumeRequest,
        ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        Box::pin(async move { Self::create_volume(self, request, ledger).await })
    }
}

#[cfg(test)]
#[path = "backend_tests.rs"]
mod tests;
