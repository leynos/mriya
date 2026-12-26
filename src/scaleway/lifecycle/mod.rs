//! Instance lifecycle helpers for the Scaleway backend.

use std::time::Duration;

use serde::Deserialize;

pub(in crate::scaleway) mod api;
pub(in crate::scaleway) mod block_volumes;
mod boot_capture;
mod boot_plan;
mod cache_attach;
mod cache_family;
pub(in crate::scaleway) use cache_family::resolve_family_or_absence;
mod create;
mod create_models;
mod create_public_ips;
mod create_recovery;
mod create_request;
mod create_response;
mod deadline;
mod http;
mod iam;
mod image;
mod image_model;
mod image_source;
mod instances;
mod ips;
pub(in crate::scaleway) mod models;
mod power;
mod products;
mod reconcile;
mod reconcile_create;
pub(in crate::scaleway) mod records;
mod recovered_root;
mod root_capture;
mod server_id;
mod user_data;
mod volume_attach;
mod volume_create;
mod volume_detach;
mod volume_types;
mod volumes;
mod wait;

pub(in crate::scaleway) use api::ListQuery;
#[cfg(test)]
pub(super) use boot_capture::CreateFailure;
pub(super) use boot_capture::{CreatedInstance, ResolvedBoot};
pub(super) use create::CreatedServer;
#[cfg(test)]
pub(super) use iam::ProjectSshKey;
pub(super) use iam::{PAGE_SIZE, SshKeyPage};
pub(super) use wait::ShutdownOutcome;

use crate::scaleway::types::{Action, InstanceId, InstanceState};

/// Per-request timeout for every Scaleway lifecycle HTTP request.
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// Production base URL for the Instances API, used as the default for
/// `ScalewayBackend::instance_api_base`.
pub(super) const SCALEWAY_INSTANCE_API_BASE: &str = "https://api.scaleway.com/instance/v1";
/// Production base URL for the Block Storage API, used as the default for
/// `ScalewayBackend::block_api_base`.
pub(super) const SCALEWAY_BLOCK_API_BASE: &str = "https://api.scaleway.com/block/v1";
/// Production base URL for the IAM API, used as the default for
/// `ScalewayBackend::iam_api_base`.
pub(super) const SCALEWAY_IAM_API_BASE: &str = "https://api.scaleway.com";

/// Reads a missing or `null` value as the type's default.
///
/// The provider uses `null` for fields that are absent in other responses, so
/// a field with a safe default treats the two the same way. Fields without a
/// safe default stay required.
///
/// # Examples
///
/// ```ignore
/// // A null action list is empty; a null boot flag is false.
/// assert!(serde_json::from_str::<CreatedServer>(
///     r#"{"id":"srv-1","state":"stopped","allowed_actions":null}"#,
/// )?
/// .allowed_actions
/// .is_empty());
/// ```
pub(super) fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Builds the default HTTP client for direct Scaleway API calls.
///
/// If the timeout-configured builder fails, it falls back to a default client
/// without the timeout, so callers that must be bounded also set a per-request
/// timeout. The backend stores one client and passes it to every request
/// builder, so a caller can inject its own client at the adapter boundary.
pub(in crate::scaleway) fn default_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// Point-in-time view of a provider instance, reduced to the fields the
/// lifecycle logic reads when deciding whether to power on or whether the
/// instance is reachable.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstanceSnapshot {
    /// Provider identifier of the instance.
    pub(crate) id: InstanceId,
    /// Provider-reported state, such as `running` or `stopped`.
    pub(crate) state: InstanceState,
    /// Actions the provider currently permits, such as `poweron`.
    pub(crate) allowed_actions: Vec<Action>,
    /// Public IPv4 address as reported by the provider, if one is assigned.
    pub(crate) public_ip: Option<String>,
}

#[cfg(test)]
mod tests;
