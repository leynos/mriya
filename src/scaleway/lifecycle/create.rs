//! Instance creation helpers for the Scaleway backend.
//!
//! The create request sends only the fields the Instances API accepts, and
//! names the boot volume explicitly so the disk that gets provisioned is the
//! one the plan chose rather than a provider default. It deliberately omits
//! `stopped` and `cloud_init`: the provider rejects both as extra keys, and a
//! server created without `stopped` is returned powered off anyway.
//!
//! Because the payload cannot carry user-data, cloud-init is uploaded through
//! the separate user-data endpoint after creation and before the instance is
//! attached to a cache volume or powered on. The `user_data` lifecycle module
//! owns that call.
//!
//! The response is decoded with a local minimal model rather than the SDK's
//! `ScalewayInstance`. The SDK type drops the `boot` flag on volume entries,
//! which is exactly the field that identifies the root volume, so it cannot
//! answer the question this module asks.

use std::collections::HashMap;

use serde::Serialize;
use uuid::Uuid;

use super::{
    super::{ScalewayBackend, ScalewayBackendError},
    InstanceSnapshot,
    created_server::{CreatedServer, CreatedVolume},
};
use crate::{
    backend::InstanceRequest,
    boot_volume::{BootVolumePlan, BootVolumeType},
    scaleway::{provider_id, types::Zone},
};

/// Suffix `boot` carries on the single volume entry the create request sends.
const BOOT_VOLUME_INDEX: &str = "0";

/// JSON body for the create-server call.
///
/// This mirrors what the code sends: the explicit boot volume and the optional
/// organization. `stopped` and `cloud_init` are deliberately absent, because
/// the provider rejects both as extra keys; user-data is uploaded separately
/// once the server exists.
///
/// # Examples
///
/// ```ignore
/// // An unset organization is omitted from the body, while the boot volume is
/// // always present at index "0".
/// let body = CreateServerRequest { .. };
/// let json = serde_json::to_value(&body)?;
/// assert!(json.get("organization").is_none());
/// assert_eq!(json["volumes"]["0"]["boot"], true);
/// ```
#[derive(Serialize)]
struct CreateServerRequest {
    /// Generated instance name, `mriya-` followed by a random UUID.
    name: String,
    /// Instance type to provision, such as `DEV1-S`.
    commercial_type: String,
    /// Identifier of the image to boot from.
    image: String,
    /// Project that will own the instance.
    project: String,
    /// Requests a routed IP address for the instance.
    routed_ip_enabled: bool,
    /// Requests that a dynamic public IP address be allocated.
    dynamic_ip_required: bool,
    /// Tags for identifying and cleaning up mriya-created instances.
    tags: Vec<String>,
    /// Optional organization identifier, omitted from the body when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    organization: Option<String>,
    /// The boot volume, always at index `"0"`.
    volumes: HashMap<String, CreateBootVolume>,
}

/// The `volumes["0"]` template for the boot disk.
///
/// `name` and `base_snapshot` are omitted: the provider derives the snapshot
/// from the `image` field, and the documented "create a volume from a snapshot
/// of an image" case leaves both optional.
///
/// # Examples
///
/// ```ignore
/// let template = CreateBootVolume {
///     volume_type: String::from("l_ssd"),
///     size: 20_000_000_000,
///     boot: true,
/// };
/// let json = serde_json::to_value(&template)?;
/// assert_eq!(json, serde_json::json!({
///     "volume_type": "l_ssd", "size": 20_000_000_000u64, "boot": true,
/// }));
/// ```
#[derive(Serialize)]
pub(in crate::scaleway) struct CreateBootVolume {
    /// Provider volume type, such as `l_ssd` or `sbs_volume`.
    volume_type: String,
    /// Disk size in bytes, aligned to the provider's 512-byte increment.
    size: u64,
    /// Marks this entry as the volume the instance boots from.
    boot: bool,
}

impl CreateBootVolume {
    /// Builds the boot entry from a resolved plan.
    ///
    /// For example, a 20 GB local plan yields `l_ssd`, `20_000_000_000`, and
    /// `boot: true`.
    fn from_plan(plan: &BootVolumePlan) -> Self {
        Self {
            volume_type: provider_id(plan.volume_type).to_owned(),
            size: plan.size_bytes,
            boot: true,
        }
    }

    /// The single index the boot entry occupies.
    pub(in crate::scaleway) const fn index() -> &'static str { BOOT_VOLUME_INDEX }
}

impl ScalewayBackend {
    /// Powers on a stopped instance only when `poweron` is an allowed action.
    ///
    /// # Errors
    ///
    /// Returns `PowerOnNotAllowed` when the snapshot is not running and does
    /// not offer `poweron`, and propagates a provider error from the power-on
    /// request.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A running snapshot needs no request at all.
    /// backend.power_on_if_needed(&zone, &running_snapshot).await?;
    ///
    /// // A stopped snapshot offering only `reboot` cannot be powered on.
    /// let err = backend.power_on_if_needed(&zone, &reboot_only).await.unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::PowerOnNotAllowed { .. }));
    /// ```
    pub(in crate::scaleway) async fn power_on_if_needed(
        &self,
        zone: &Zone,
        snapshot: &InstanceSnapshot,
    ) -> Result<(), ScalewayBackendError> {
        if snapshot.state.as_str() == "running" {
            return Ok(());
        }

        if snapshot
            .allowed_actions
            .iter()
            .any(|action| action.as_str() == "poweron")
        {
            self.power_on_instance(zone, snapshot.id.as_str()).await?;
            return Ok(());
        }

        Err(ScalewayBackendError::PowerOnNotAllowed {
            instance_id: snapshot.id.as_str().to_owned(),
            state: snapshot.state.as_str().to_owned(),
        })
    }

    /// Creates a Scaleway instance that the provider returns powered off.
    ///
    /// The boot volume is sent explicitly at index `"0"`, so the disk size and
    /// storage type are the resolved plan's rather than a provider default.
    /// The request carries no lifecycle or user-data fields: the provider
    /// creates the server stopped without being asked, and cloud-init
    /// user-data is uploaded separately before power-on.
    ///
    /// # Errors
    ///
    /// Returns `Provider`/network failures, and `InstanceTypeUnavailable` when
    /// the requested instance type is not available in the selected zone.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A well-formed request returns the instance as the provider reports it.
    /// let instance = backend
    ///     .create_instance_stopped(&request, "img-1", &plan)
    ///     .await?;
    /// assert_eq!(instance.state, "stopped");
    ///
    /// // An instance type the zone does not offer is reported by name.
    /// let err = backend
    ///     .create_instance_stopped(&request, "img-1", &plan)
    ///     .await
    ///     .unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::InstanceTypeUnavailable { .. }));
    /// ```
    pub(in crate::scaleway) async fn create_instance_stopped(
        &self,
        request: &InstanceRequest,
        image_id: &str,
        plan: &BootVolumePlan,
    ) -> Result<CreatedServer, ScalewayBackendError> {
        let url = format!("{}/zones/{}/servers", self.instance_api_base, request.zone);
        let name = format!("mriya-{}", Uuid::new_v4().simple());
        let tags = Self::instance_tags(
            self.test_run_id.as_deref(),
            request.run_id.as_deref(),
            request.expires_at_unix_seconds,
        );
        let mut volumes = HashMap::new();
        volumes.insert(
            CreateBootVolume::index().to_owned(),
            CreateBootVolume::from_plan(plan),
        );
        let payload = CreateServerRequest {
            name,
            commercial_type: request.instance_type.clone(),
            image: image_id.to_owned(),
            project: request.project_id.clone(),
            routed_ip_enabled: true,
            dynamic_ip_required: true,
            tags,
            organization: request.organisation_id.clone(),
            volumes,
        };

        let response = super::HTTP_CLIENT
            .post(&url)
            .header("X-Auth-Token", &self.config.secret_key)
            .json(&payload)
            .send()
            .await
            .map_err(|err| ScalewayBackendError::Provider {
                message: err.to_string(),
            })?;

        let status = response.status();
        let body = response.bytes().await.map_err(|err| {
            let message = if status.is_success() {
                format!(
                    "the provider reported {status} but its response body could not be read \
                     ({err}); a server may exist and was not cleaned up"
                )
            } else {
                err.to_string()
            };
            ScalewayBackendError::Provider { message }
        })?;

        if status.is_success() {
            return self.finish_create_response(request, &body).await;
        }

        let message = String::from_utf8_lossy(&body).into_owned();
        if let Ok(api_err) = serde_json::from_slice::<scaleway_rs::ScalewayApiError>(&body)
            && Self::is_instance_type_error(&api_err, request)
        {
            return Err(ScalewayBackendError::InstanceTypeUnavailable {
                instance_type: request.instance_type.clone(),
                zone: request.zone.clone(),
            });
        }

        Err(ScalewayBackendError::Rejected { message })
    }
}

/// Reports the boot entry's storage type when the provider sends one.
///
/// Kept here so `create` and the root capture agree on what "the provider
/// reported a type" means.
pub(in crate::scaleway) fn reported_volume_type(volume: &CreatedVolume) -> Option<BootVolumeType> {
    volume
        .volume_type
        .as_deref()
        .and_then(|value| crate::scaleway::parse_volume_type(value).ok())
}
