//! Block Storage volume creation helpers for the Scaleway backend.
//!
//! Volume creation uses the Instances API, which owns Basic Block Storage
//! (`b_ssd`) volumes. The allocation tag is written to the request before it is
//! sent, so an ambiguous create can be reconciled exactly as a server can.

use serde::{Deserialize, Serialize};

use super::{
    HTTP_CLIENT,
    api::{Operation, classify_error, request_error},
    create::CreateReply,
};
use crate::{
    ownership::{
        AllocationScope,
        AllocationTag,
        Disposition,
        PendingCreate,
        ResourceKind,
        ResourceLedger,
        ResourceRef,
    },
    scaleway::{ScalewayBackend, ScalewayBackendError},
    volume::{VolumeHandle, VolumeRequest},
};

/// Volume type requested for cache volumes (Scaleway Block Storage SSD).
const VOLUME_TYPE_BLOCK: &str = "b_ssd";

/// JSON body for the create-volume call.
///
/// The body scopes the volume to `project` alone: the Instances API accepts
/// precisely one of `project` and `organization`, marks `organization`
/// deprecated, and rejects a body containing both.
///
/// # Examples
///
/// ```ignore
/// // An untagged volume omits that key entirely; the project scopes it.
/// let body = CreateVolumeRequest {
///     name: String::from("mriya-cache"),
///     size: 20_000_000_000,
///     volume_type: String::from(VOLUME_TYPE_BLOCK),
///     project: String::from("proj-1"),
///     tags: Vec::new(),
/// };
/// let json = serde_json::to_value(&body)?;
/// assert_eq!(json["volume_type"], "b_ssd");
/// assert_eq!(json["project"], "proj-1");
/// assert!(json.get("organization").is_none());
/// assert!(json.get("tags").is_none());
/// ```
#[derive(Serialize)]
struct CreateVolumeRequest {
    /// Volume name as supplied by the caller.
    name: String,
    /// Volume size in bytes, taken from `VolumeRequest::size_bytes`.
    size: u64,
    /// Provider volume type; always `VOLUME_TYPE_BLOCK` here.
    volume_type: String,
    /// Project that will own the volume.
    project: String,
    /// Tags for identifying cache volumes; omitted from the body when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
}

/// Wrapper for the volume object returned by a successful create call.
///
/// # Examples
///
/// ```ignore
/// // The provider nests the volume under `volume`. Both `id` and `zone` are
/// // required, so both must be present for this to deserialize.
/// let response: CreateVolumeResponse = serde_json::from_str(
///     r#"{"volume":{"id":"vol-1","zone":"fr-par-1"}}"#,
/// )?;
/// assert_eq!(response.volume.id, "vol-1");
/// assert_eq!(response.volume.zone, "fr-par-1");
/// ```
#[derive(Deserialize)]
struct CreateVolumeResponse {
    /// The created volume as reported by the provider.
    volume: ScalewayVolume,
}

/// The subset of the provider's volume object that creation reads.
///
/// # Examples
///
/// ```ignore
/// // Unknown provider fields are ignored; the identifier and zone are kept.
/// let volume: ScalewayVolume = serde_json::from_str(
///     r#"{"id":"vol-1","zone":"fr-par-1","extra":"ignored"}"#,
/// )?;
/// assert_eq!(volume.id, "vol-1");
/// assert_eq!(volume.zone, "fr-par-1");
/// ```
#[derive(Deserialize)]
struct ScalewayVolume {
    /// Provider identifier of the volume.
    id: String,
    /// Zone in which the provider placed the volume.
    #[serde(default)]
    zone: String,
}

/// One create-volume call awaiting its response.
struct VolumeCreateCall<'a> {
    /// The volume request that produced the call.
    request: &'a VolumeRequest,
    /// The prepared HTTP request.
    request_body: reqwest::RequestBuilder,
    /// Allocation tag used to reconcile an ambiguous outcome.
    tag: &'a AllocationTag,
    /// Scope used to reconcile an ambiguous outcome.
    scope: &'a AllocationScope,
}

/// A create-volume response awaiting classification.
struct VolumeCreateResponse<'a> {
    /// The request that produced the response.
    request: &'a VolumeRequest,
    /// Allocation tag used to reconcile an ambiguous outcome.
    tag: &'a AllocationTag,
    /// Scope used to reconcile an ambiguous outcome.
    scope: &'a AllocationScope,
    /// HTTP status the provider returned.
    status: reqwest::StatusCode,
    /// Response body bytes.
    body: &'a [u8],
}

impl ScalewayBackend {
    /// Creates a new Block Storage volume and records it as owned.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::VolumeCreateFailed`] when the provider
    /// rejects the creation request, a provider error when no response
    /// arrives, and [`ScalewayBackendError::AllocationOutcomeUnknown`] when an
    /// ambiguous request could not be reconciled by tag.
    pub(in crate::scaleway) async fn create_volume(
        &self,
        request: &VolumeRequest,
        ledger: &ResourceLedger,
    ) -> Result<VolumeHandle, ScalewayBackendError> {
        ledger
            .persist_initial()
            .map_err(|error| ScalewayBackendError::Journal {
                message: error.message,
            })?;
        // A crash during the POST must leave a record that the request was in
        // flight, so recovery does not treat an empty listing as settled.
        ledger
            .mark_pending_create(PendingCreate::Volume)
            .map_err(|error| ScalewayBackendError::Journal {
                message: error.message,
            })?;

        let handle = match self.create_or_reconcile_volume(request, ledger).await {
            Ok(handle) => handle,
            Err(error @ ScalewayBackendError::AllocationOutcomeUnknown { .. }) => {
                ledger.mark_outcome_unknown();
                return Err(error);
            }
            Err(error) => {
                if ledger.clear_pending_create().is_err() {
                    ledger.mark_outcome_unknown();
                }
                return Err(error);
            }
        };
        if let Err(error) = ledger.record_durable(
            ResourceRef::instance_volume(&handle.id, &handle.zone),
            Disposition::Owned,
        ) {
            // The volume exists but is not durably recorded. Keeping the
            // unknown-outcome flag makes recovery look it up by tag.
            ledger.mark_outcome_unknown();
            return Err(ScalewayBackendError::Journal {
                message: error.to_string(),
            });
        }
        if ledger.clear_pending_create().is_err() {
            ledger.mark_outcome_unknown();
        }
        Ok(handle)
    }

    /// Creates the volume, reconciling an ambiguous response by allocation tag.
    async fn create_or_reconcile_volume(
        &self,
        request: &VolumeRequest,
        ledger: &ResourceLedger,
    ) -> Result<VolumeHandle, ScalewayBackendError> {
        let tag = ledger.tag();
        let scope = ledger.scope();
        let url = self.instance_zone_url(&request.zone, "volumes");
        let payload = CreateVolumeRequest {
            name: request.name.clone(),
            size: request.size_bytes,
            volume_type: String::from(VOLUME_TYPE_BLOCK),
            project: request.project_id.clone(),
            tags: Self::volume_tags(self.test_run_id.as_deref(), Some(tag.as_str())),
        };

        let request_body = self
            .authorized(HTTP_CLIENT.post(&url))
            .json(&payload)
            .timeout(super::HTTP_TIMEOUT);
        let call = VolumeCreateCall {
            request,
            request_body,
            tag: &tag,
            scope: &scope,
        };
        let (status, body) = match self.create_volume_response(call).await? {
            CreateReply::Received { status, body } => (status, body),
            CreateReply::Reconciled(handle) => return Ok(handle),
        };

        self.classify_volume_response(VolumeCreateResponse {
            request,
            tag: &tag,
            scope: &scope,
            status,
            body: &body,
        })
        .await
    }

    /// Sends the create request, reconciling an unreachable or unreadable
    /// response by allocation tag.
    ///
    /// A definitive client rejection stays a rejection even when its body is
    /// unreadable, because the provider decided and the allocation cannot
    /// exist.
    async fn create_volume_response(
        &self,
        call: VolumeCreateCall<'_>,
    ) -> Result<CreateReply<VolumeHandle>, ScalewayBackendError> {
        let VolumeCreateCall {
            request,
            request_body,
            tag,
            scope,
        } = call;
        let response = match request_body.send().await {
            Ok(response) => response,
            Err(error) if error.is_connect() => {
                return Err(request_error(Operation("create volume"), &error));
            }
            Err(error) => {
                return self
                    .reconcile_created_volume(tag, scope, &error.to_string())
                    .await
                    .map(CreateReply::Reconciled);
            }
        };

        let status = response.status();
        match response.bytes().await {
            Ok(body) => Ok(CreateReply::Received {
                status,
                body: body.to_vec(),
            }),
            Err(error) if status.is_client_error() => {
                Err(ScalewayBackendError::VolumeCreateFailed {
                    name: request.name.clone(),
                    zone: request.zone.clone(),
                    message: classify_error(
                        Operation("create volume"),
                        status,
                        format!("response body could not be read: {error}").as_bytes(),
                    )
                    .to_string(),
                })
            }
            Err(error) => self
                .reconcile_created_volume(tag, scope, &error.to_string())
                .await
                .map(CreateReply::Reconciled),
        }
    }

    /// Maps a create response body to a handle, a rejection, or an attempt to
    /// reconcile an allocation the provider may have made.
    async fn classify_volume_response(
        &self,
        response: VolumeCreateResponse<'_>,
    ) -> Result<VolumeHandle, ScalewayBackendError> {
        let VolumeCreateResponse {
            request,
            tag,
            scope,
            status,
            body,
        } = response;
        if status.is_success() {
            return match serde_json::from_slice::<CreateVolumeResponse>(body) {
                Ok(parsed) if parsed.volume.id.trim().is_empty() => {
                    // A handle without an identifier cannot be cleaned up by
                    // ID, so treat it like an unreadable success and look the
                    // volume up by its allocation tag instead.
                    self.reconcile_created_volume(tag, scope, "create volume returned a blank id")
                        .await
                }
                Ok(parsed) => {
                    Self::ensure_created_zone(&parsed.volume, request, tag, scope)?;
                    Ok(VolumeHandle::new(parsed.volume.id, request.zone.clone()))
                }
                Err(error) => {
                    self.reconcile_created_volume(tag, scope, &error.to_string())
                        .await
                }
            };
        }

        let text = String::from_utf8_lossy(body).into_owned();
        if status.is_client_error() {
            return Err(ScalewayBackendError::VolumeCreateFailed {
                name: request.name.clone(),
                zone: request.zone.clone(),
                message: classify_error(Operation("create volume"), status, text.as_bytes())
                    .to_string(),
            });
        }

        self.reconcile_created_volume(
            tag,
            scope,
            &format!("provider answered {}", status.as_u16()),
        )
        .await
    }

    /// Rejects a create response that names a zone other than the request's.
    ///
    /// Adopting the response zone would make cleanup act where the volume is
    /// not. The volume exists but cannot be addressed under the ledger's
    /// scope, so the outcome is reported as unknown: an ordinary provider
    /// error would clear the pending marker and lose the recovery tag.
    fn ensure_created_zone(
        volume: &ScalewayVolume,
        request: &VolumeRequest,
        tag: &AllocationTag,
        scope: &AllocationScope,
    ) -> Result<(), ScalewayBackendError> {
        if volume.zone.trim().is_empty() || volume.zone == request.zone {
            return Ok(());
        }
        Err(ScalewayBackendError::AllocationOutcomeUnknown {
            kind: ResourceKind::InstanceVolume,
            tag: tag.as_str().to_owned(),
            zone: scope.zone.clone(),
            detail: format!(
                "create volume returned {id} in zone {actual}, but {zone} was requested",
                id = volume.id,
                actual = volume.zone,
                zone = request.zone
            ),
        })
    }

    /// Reconciles an ambiguous volume create, or reports an unknown outcome.
    async fn reconcile_created_volume(
        &self,
        tag: &AllocationTag,
        scope: &AllocationScope,
        detail: &str,
    ) -> Result<VolumeHandle, ScalewayBackendError> {
        let unknown = |reason: String| ScalewayBackendError::AllocationOutcomeUnknown {
            kind: ResourceKind::InstanceVolume,
            tag: tag.to_string(),
            zone: scope.zone.clone(),
            detail: reason,
        };
        // A failed lookup is the unknown case: the POST may have created the
        // volume, and the tag is the only durable way to find it later.
        match self.reconcile_volume(tag, scope).await {
            // A handle without an identifier cannot be addressed by later
            // operations; the tag is the only durable way back to it.
            Ok(Some(volume)) if volume.id.trim().is_empty() => Err(unknown(format!(
                "{detail}; the reconciled volume has no id"
            ))),
            Ok(Some(volume)) => Ok(VolumeHandle::new(
                volume.id,
                if volume.zone.trim().is_empty() {
                    scope.zone.clone()
                } else {
                    volume.zone
                },
            )),
            Ok(None) => Err(unknown(detail.to_owned())),
            Err(error) => Err(unknown(format!("{detail}; reconciliation failed: {error}"))),
        }
    }
}
