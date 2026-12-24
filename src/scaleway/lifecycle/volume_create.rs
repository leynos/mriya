//! Block Storage volume creation for the Scaleway backend.
//!
//! Scaleway retired new Block Storage volume creation through the Instances API
//! on 30 April 2025. Creation therefore targets the Block Storage v1 API, whose
//! create response is the unwrapped `Volume` object. Before creating anything
//! the backend checks that the requested performance tier is in stock for the
//! zone, so an unsupported tier fails without a provider-side allocation.

use uuid::Uuid;

use super::{
    super::{ScalewayBackend, ScalewayBackendError, types::VolumeTypesResponse},
    volume_create_body::decode_created_volume,
    volume_create_request::{CreateVolumeRequest, FromEmpty},
};
use crate::volume::{VolumeHandle, VolumeRequest};

/// Status and body of a create response that may have created a volume.
struct CreateOutcome {
    /// HTTP status the provider returned.
    status: reqwest::StatusCode,
    /// Response body text.
    body: String,
}

/// Reports whether a failed create may still have produced the volume.
///
/// A client error proves the request was refused; any other status, including
/// an unreadable body after a gateway failure, leaves that open.
pub(in crate::scaleway) fn may_have_created(status: reqwest::StatusCode) -> bool {
    !status.is_client_error()
}

impl ScalewayBackend {
    /// Reports that a volume create may have allocated a resource whose
    /// identifier could not be learned or used.
    ///
    /// The request reached the provider before the failure, so a volume can
    /// exist even though its response could not be read or did not name a
    /// usable identifier.
    fn note_uncertain_volume(&self, request: &VolumeRequest, detail: &str) {
        self.notify_lifecycle(
            &crate::bench::lifecycle::LifecycleEvent::AllocationUncertain {
                provider: String::from(super::super::backend_impl::PROVIDER_NAME),
                location: request.zone.clone(),
                reason: format!("the create response for volume {:?} {detail}", request.name),
                resource_id: None,
            },
        );
    }

    /// Creates a new Block Storage volume and returns its handle.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::VolumeRequest`] when the request is not
    /// creation-ready, and [`ScalewayBackendError::VolumeTierUnavailable`] when
    /// the zone does not stock the requested tier; neither sends a create
    /// request.
    ///
    /// Returns [`ScalewayBackendError::VolumeCreateFailed`] when the provider
    /// rejects the create request. The same variant is returned after
    /// reconciliation when the outcome is ambiguous: a successful response
    /// whose body cannot be read, whose identifier is blank or unusable, or
    /// whose zone or project does not match the request, or whose tags do not
    /// carry the per-attempt tag. The lifecycle event reports such an
    /// allocation as uncertain, because a volume may exist without a usable
    /// identifier here, and the message names the attempt tag so an operator
    /// can find and remove it.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A successful create returns the provider's identifier for the volume.
    /// let handle = backend.create_volume(&request).await?;
    /// assert_eq!(handle.id, "11111111-1111-1111-1111-111111111111");
    ///
    /// // A rejected create names the volume and the provider's message.
    /// let err = backend.create_volume(&request).await.unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::VolumeCreateFailed { .. }));
    /// ```
    pub(in crate::scaleway) async fn create_volume(
        &self,
        request: &VolumeRequest,
    ) -> Result<VolumeHandle, ScalewayBackendError> {
        request.validate()?;
        self.ensure_volume_tier_available(&request.zone, request.tier)
            .await?;

        let url = format!("{}/zones/{}/volumes", self.block_api_base, request.zone);
        // A per-attempt tag makes a volume created by a request whose response
        // was lost identifiable, so reconciliation can delete only that
        // volume.
        let attempt_tag = format!("mriya-init-{}", Uuid::new_v4().simple());
        let mut tags = Self::volume_tags(self.test_run_id.as_deref());
        tags.push(attempt_tag.clone());
        let payload = CreateVolumeRequest {
            name: &request.name,
            project_id: &request.project_id,
            perf_iops: request.tier.perf_iops(),
            from_empty: FromEmpty {
                size: request.size_bytes,
            },
            tags,
        };

        let response = match super::http::send_raw(
            super::HTTP_CLIENT
                .post(&url)
                .header("X-Auth-Token", &self.config.secret_key)
                .json(&payload),
        )
        .await
        {
            Ok(response) => response,
            Err(error) => {
                // The headers never arrived, so the provider may still have
                // accepted the request; record the same uncertainty as the
                // other ambiguous outcomes before reconciling.
                self.note_uncertain_volume(request, "could not be read");
                return Err(self
                    .reconcile_ambiguous_create(request, &attempt_tag, error.to_string())
                    .await);
            }
        };

        let status = response.status();
        let body = match response.text().await {
            Ok(body) => body,
            Err(error) => {
                // The received status still classifies the outcome. A 4xx is a
                // definite refusal even when its body is unreadable, so it must
                // not be reconciled as a create that may still be in flight;
                // only the other statuses may have been accepted.
                if !may_have_created(status) {
                    return Err(ScalewayBackendError::VolumeCreateFailed {
                        name: request.name.clone(),
                        zone: request.zone.clone(),
                        message: format!("provider returned {status}; body unreadable: {error}"),
                    });
                }
                self.note_uncertain_volume(request, "could not be read");
                return Err(self
                    .reconcile_ambiguous_create(request, &attempt_tag, error.to_string())
                    .await);
            }
        };

        self.interpret_create_response(request, &attempt_tag, CreateOutcome { status, body })
            .await
    }

    /// Turns the create response into a handle or an error.
    ///
    /// A success body that cannot be parsed, a success body whose identifier is
    /// blank or unusable, a success body that names a different zone or
    /// project, a success body without the per-attempt tag, and any other
    /// non-success status that is not a client error all take the
    /// reconciliation route, because the provider may have created the volume
    /// and the attempt tag can still identify it. A client-error status is a
    /// definite refusal.
    async fn interpret_create_response(
        &self,
        request: &VolumeRequest,
        attempt_tag: &str,
        outcome: CreateOutcome,
    ) -> Result<VolumeHandle, ScalewayBackendError> {
        let CreateOutcome { status, body } = outcome;
        if status.is_success() {
            let volume = match decode_created_volume(request, attempt_tag, &body) {
                Ok(volume) => volume,
                Err(failure) => {
                    // The response cannot prove this attempt owns a volume, so
                    // the attempt tag is used to reconcile the allocation.
                    self.note_uncertain_volume(request, failure.note);
                    return Err(self
                        .reconcile_ambiguous_create(request, attempt_tag, failure.cause)
                        .await);
                }
            };
            let handle = VolumeHandle {
                id: volume.id,
                zone: volume.zone,
            };
            // A volume is a billed resource like any other, so the benchmark
            // sink must hear about it; otherwise a retained cache volume is
            // invisible to a campaign's residual record.
            self.notify_lifecycle(&crate::bench::lifecycle::LifecycleEvent::ResourceCreated {
                provider: String::from(super::super::backend_impl::PROVIDER_NAME),
                resource_id: handle.id.clone(),
                location: request.zone.clone(),
                product: String::from("block-storage"),
            });
            return Ok(handle);
        }

        if may_have_created(status) {
            // A readable non-success body does not prove the request was
            // refused: a redirect or a gateway failure can still have created
            // the volume, so name the status rather than a read failure.
            self.note_uncertain_volume(request, &format!("returned {status}"));
            return Err(self
                .reconcile_ambiguous_create(
                    request,
                    attempt_tag,
                    format!("provider returned {status}: {body}"),
                )
                .await);
        }

        Err(ScalewayBackendError::VolumeCreateFailed {
            name: request.name.clone(),
            zone: request.zone.clone(),
            message: body,
        })
    }

    /// Fails unless the zone lists the requested tier.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::VolumeTierUnavailable`] when the tier is
    /// absent from the zone's volume types, and a provider error when the list
    /// cannot be read.
    async fn ensure_volume_tier_available(
        &self,
        zone: &str,
        tier: crate::volume::VolumeTier,
    ) -> Result<(), ScalewayBackendError> {
        let url = format!("{}/zones/{zone}/volume-types", self.block_api_base);
        let response = super::http::checked_response(
            super::HTTP_CLIENT
                .get(&url)
                .header("X-Auth-Token", &self.config.secret_key),
        )
        .await?;
        let listing: VolumeTypesResponse =
            response
                .json()
                .await
                .map_err(|err| ScalewayBackendError::Provider {
                    message: err.to_string(),
                })?;

        let is_listed = listing
            .volume_types
            .iter()
            .any(|candidate| candidate.volume_type == tier.as_str());
        if is_listed {
            return Ok(());
        }

        Err(ScalewayBackendError::VolumeTierUnavailable {
            tier,
            zone: zone.to_owned(),
        })
    }
}
