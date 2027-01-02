//! Block Storage volume creation helpers for the Scaleway backend.
//!
//! Volume creation uses the Instances API, which owns Basic Block Storage
//! (`b_ssd`) volumes. The allocation tag is written to the request before it is
//! sent, so an ambiguous create can be reconciled exactly as a server can.

mod models;

use reqwest::Method;

use self::models::{CreateVolumeRequest, CreateVolumeResponse, ScalewayVolume, VOLUME_TYPE_BLOCK};
use super::{
    super::ports::ProviderEvents,
    create::CreateReply,
    http::{FailureBody, ProviderFailure, decode_json, read_body_keeping_partial},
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
    scaleway::{ScalewayBackend, ScalewayBackendError, backend_impl::ensure_scope_matches},
    volume::{VolumeHandle, VolumeRequest},
};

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
    /// A readable 4xx answer is a definite refusal and clears the in-flight
    /// marker. A connect failure proves the request never reached the provider
    /// and is reported as a provider request error without reconciliation. A
    /// timeout or other transport failure after the request may have been sent,
    /// a 3xx or 5xx answer, an unreadable or undecodable success body is
    /// reconciled by allocation tag; an unresolved reconciliation reports
    /// [`ScalewayBackendError::AllocationOutcomeUnknown`], keeps the pending
    /// marker in place, and emits an `AllocationUncertain` lifecycle event.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::Validation`] when the request's zone or
    /// project differs from the ledger's scope,
    /// [`ScalewayBackendError::VolumeCreateFailed`] when the provider rejects
    /// the creation request, a provider error when the connection cannot be
    /// established, and [`ScalewayBackendError::AllocationOutcomeUnknown`] when
    /// an ambiguous request could not be reconciled by tag.
    pub(in crate::scaleway) async fn create_volume(
        &self,
        request: &VolumeRequest,
        ledger: &ResourceLedger,
    ) -> Result<VolumeHandle, ScalewayBackendError> {
        // The POST and reconciliation must use the same scope: the request
        // names the zone and project, while recovery lists by the ledger's
        // scope. A mismatch would create a volume the journal cannot find, so
        // it is refused before any journal write or provider request.
        ensure_scope_matches(&request.zone, &request.project_id, ledger, "volume")?;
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
                if let ScalewayBackendError::AllocationOutcomeUnknown { detail, .. } = &error {
                    self.report_allocation_uncertain(&ledger.scope(), detail);
                }
                ledger.mark_outcome_unknown_tolerant();
                return Err(error);
            }
            Err(error) => {
                if ledger.clear_pending_create().is_err() {
                    ledger.mark_outcome_unknown_tolerant();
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
            ledger.mark_outcome_unknown_tolerant();
            return Err(ScalewayBackendError::Journal {
                message: error.to_string(),
            });
        }
        if ledger.clear_pending_create().is_err() {
            ledger.mark_outcome_unknown_tolerant();
        }
        self.notify_lifecycle(&crate::bench::lifecycle::LifecycleEvent::ResourceCreated {
            provider: String::from(crate::scaleway::backend_impl::PROVIDER_NAME),
            resource_id: handle.id.clone(),
            location: request.zone.clone(),
            product: String::from("block-storage"),
        });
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
        let url = self.instance_url(&format!("/zones/{}/volumes", request.zone));
        let payload = CreateVolumeRequest {
            name: request.name.clone(),
            size: request.size_bytes,
            volume_type: String::from(VOLUME_TYPE_BLOCK),
            project: request.project_id.clone(),
            tags: Self::volume_tags(self.test_run_id.as_deref(), Some(tag.as_str())),
        };

        let request_body = self.request(Method::POST, &url).json(&payload);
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

    /// Sends the create request, reconciling a timed-out or unreadable
    /// response by allocation tag.
    ///
    /// A connect failure is reported as a provider request failure without
    /// reconciliation because the request never reached the provider. A timeout
    /// after the request may have been sent, or any other send failure, is
    /// ambiguous and reconciled by tag. A 4xx rejection with an unreadable body
    /// stays a rejection because the status itself is the provider's definite
    /// refusal.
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
                return Err(ScalewayBackendError::Provider {
                    message: format!("Request: {error}"),
                });
            }
            Err(error) if error.is_timeout() => {
                // A timeout does not prove the provider rejected the POST: it
                // may have accepted the volume and withheld its response. Keep
                // reconciling by tag and let the caller preserve the pending
                // marker if no volume is found.
                return self
                    .reconcile_created_volume(
                        tag,
                        scope,
                        &format!("create volume request timed out: {error}"),
                    )
                    .await
                    .map(CreateReply::Reconciled);
            }
            Err(error) => {
                return self
                    .reconcile_created_volume(tag, scope, &error.to_string())
                    .await
                    .map(CreateReply::Reconciled);
            }
        };

        let status = response.status();
        let (body, read_error) = read_body_keeping_partial(response).await;
        match read_error {
            None => Ok(CreateReply::Received { status, body }),
            Some(error) if status.is_client_error() => {
                Err(ScalewayBackendError::VolumeCreateFailed {
                    name: request.name.clone(),
                    zone: request.zone.clone(),
                    message: ProviderFailure {
                        status: status.as_u16(),
                        body: FailureBody::Unreadable(error),
                    }
                    .render(),
                })
            }
            Some(error) => self
                .reconcile_created_volume(tag, scope, &error)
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
            return match decode_json::<CreateVolumeResponse>(body) {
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
                message: ProviderFailure {
                    status: status.as_u16(),
                    body: FailureBody::Readable(text),
                }
                .render(),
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
            Ok(Some(volume)) => {
                ProviderEvents::record_known_resource(self, "volume", &volume.id);
                Ok(VolumeHandle::new(
                    volume.id,
                    if volume.zone.trim().is_empty() {
                        scope.zone.clone()
                    } else {
                        volume.zone
                    },
                ))
            }
            Ok(None) => Err(unknown(detail.to_owned())),
            Err(error) => Err(unknown(format!("{detail}; reconciliation failed: {error}"))),
        }
    }
}
