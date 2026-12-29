//! Instance creation helpers for the Scaleway backend.
//!
//! The create request sends only the fields the Instances API accepts, and
//! names the boot volume explicitly so the disk that gets provisioned is the
//! one the plan chose rather than a provider default. The body scopes the
//! server to the project identifier alone: the provider accepts precisely one
//! of `project` and `organization` and rejects a body containing both. It
//! deliberately omits `stopped` and `cloud_init`: the provider rejects both as
//! extra keys, and a server created without `stopped` is returned powered off
//! anyway.
//!
//! Because the payload cannot carry user-data, cloud-init is uploaded through
//! the separate user-data endpoint after creation and before the instance is
//! attached to a cache volume or powered on. The `user_data` lifecycle module
//! owns that call.
//!
//! Every create also carries the run's allocation tag. If the response is lost
//! or unreadable, that tag is the only durable correlation with the provider,
//! so reconciliation lists by tag and either recovers the server or reports
//! that the outcome is unknown.
//!
//! The response is decoded with a local model rather than a rigid provider
//! server type. A full schema that requires every volume entry to carry a
//! `name` and a numeric `size` fails on an SBS root entry, which omits `name`
//! and reports `size: null`. The local model requires only the server fields
//! lifecycle decisions read, and keeps volume entries as raw JSON until a
//! caller selects the one it needs.

use std::collections::HashMap;

use reqwest::Method;

pub(in crate::scaleway) use super::create_models::{
    CreateReply,
    CreateServerResponse,
    CreatedServer,
    CreatedVolume,
    reported_volume_type,
};
use super::{
    super::{ScalewayBackend, ScalewayBackendError},
    boot_capture::ResolvedBoot,
    create_request::{CreateBootVolume, CreateServerRequest},
    create_response::CreateRecovery,
    http::{FailureBody, ProviderFailure, ResponseError, read_body_keeping_partial},
};
use crate::{backend::InstanceRequest, ownership::ResourceLedger};

/// A create-server response awaiting classification.
struct CreateResponse<'a> {
    /// Request, tag, scope, and ledger shared with the recovery paths.
    recovery: CreateRecovery<'a>,
    /// HTTP status the provider returned.
    status: reqwest::StatusCode,
    /// Response body bytes.
    body: &'a [u8],
}

/// An unreadable create response and the failure that interrupted it.
struct UnreadableCreate<'a> {
    /// HTTP status the provider returned.
    status: reqwest::StatusCode,
    /// Bytes received before the read failed.
    body: &'a [u8],
    /// Read failure rendered as text.
    error: String,
}

impl ScalewayBackend {
    /// Creates a Scaleway instance that the provider returns powered off.
    ///
    /// The boot volume is sent explicitly at index `"0"`, so the disk size and
    /// storage type are the resolved plan's rather than a provider default.
    /// The body scopes the server to `request.project_id` and never sends
    /// `organisation_id`: the Instances API accepts precisely one of `project`
    /// and `organization` and rejects a body containing both. The request
    /// carries no lifecycle or user-data fields either: the provider creates
    /// the server stopped without being asked, and cloud-init user-data is
    /// uploaded separately before power-on.
    ///
    /// The body names the server after the allocation tag so an operator
    /// reading the console sees the same identifier the journal records.
    ///
    /// # Errors
    ///
    /// Returns `InstanceTypeUnavailable` when the provider identifies the
    /// requested type as the problem, a classified provider error for other
    /// rejections, and [`ScalewayBackendError::AllocationOutcomeUnknown`] when
    /// an ambiguous request could not be reconciled by tag.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A scoped ledger bounds the scope every recorded resource belongs to.
    /// let ledger = ResourceLedger::in_memory(AllocationScope::new("fr-par-1", "proj-1"));
    ///
    /// // A well-formed request returns the instance as the provider reports it.
    /// let instance = backend
    ///     .create_instance_stopped(&request, &resolved, &ledger)
    ///     .await?;
    /// assert_eq!(instance.state, "stopped");
    ///
    /// // An instance type the zone does not offer is reported by name.
    /// let err = backend
    ///     .create_instance_stopped(&request, &resolved, &ledger)
    ///     .await
    ///     .unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::InstanceTypeUnavailable { .. }));
    /// ```
    pub(in crate::scaleway) async fn create_instance_stopped(
        &self,
        request: &InstanceRequest,
        resolved: &ResolvedBoot,
        ledger: &ResourceLedger,
    ) -> Result<CreatedServer, ScalewayBackendError> {
        let tag = ledger.tag();
        let scope = ledger.scope();
        let recovery = CreateRecovery {
            request,
            tag: &tag,
            scope: &scope,
            ledger,
            run_identity: self.run_identity.as_ref(),
        };
        if let Some(reason) = self.work_stopped_reason() {
            return Err(ScalewayBackendError::Stopped(reason));
        }
        let url = self.instance_url(&format!("/zones/{}/servers", request.zone));
        let name = format!("mriya-{}", tag.suffix());
        let tags = Self::instance_tags_with_identity(
            self.test_run_id.as_deref(),
            Some(tag.as_str()),
            self.run_identity.as_ref(),
        );
        let mut volumes = HashMap::new();
        volumes.insert(
            CreateBootVolume::index().to_owned(),
            CreateBootVolume::from_plan(&resolved.plan),
        );
        let payload = CreateServerRequest {
            name,
            commercial_type: request.instance_type.clone(),
            image: resolved.image_id.clone(),
            project: request.project_id.clone(),
            routed_ip_enabled: true,
            dynamic_ip_required: true,
            tags,
            volumes,
        };

        let request_body = self.request(Method::POST, &url).json(&payload);
        let (status, body) = match self.create_server_response(&recovery, request_body).await? {
            CreateReply::Received { status, body } => (status, body),
            CreateReply::Reconciled(server) => return Ok(server),
        };

        self.classify_create_response(CreateResponse {
            recovery,
            status,
            body: &body,
        })
        .await
    }

    /// Sends the create request, reconciling an unreachable or unreadable
    /// response by allocation tag.
    ///
    /// A connect failure or timeout reports a provider request failure without
    /// reconciliation, because no response arrived to classify. Any other send
    /// failure, such as a connection closed after the request was sent, is
    /// ambiguous and reconciled by tag.
    async fn create_server_response(
        &self,
        recovery: &CreateRecovery<'_>,
        request_body: reqwest::RequestBuilder,
    ) -> Result<CreateReply<CreatedServer>, ScalewayBackendError> {
        let response = match request_body.send().await {
            Ok(response) => response,
            Err(error) => return self.classify_send_failure(recovery, &error).await,
        };

        let status = response.status();
        let (body, read_error) = read_body_keeping_partial(response).await;
        match read_error {
            None => Ok(CreateReply::Received { status, body }),
            Some(error) => {
                self.classify_unreadable_create(
                    recovery,
                    UnreadableCreate {
                        status,
                        body: &body,
                        error,
                    },
                )
                .await
            }
        }
    }

    /// Classifies a create request that failed before any response arrived.
    ///
    /// A connect failure or timeout reports a provider request failure without
    /// reconciliation, because no response arrived to classify; a stop recorded
    /// meanwhile may still have left a tagged server behind, so it is recovered
    /// first. Any other send failure, such as a connection closed after the
    /// request was sent, is ambiguous and reconciled by tag.
    async fn classify_send_failure(
        &self,
        recovery: &CreateRecovery<'_>,
        error: &reqwest::Error,
    ) -> Result<CreateReply<CreatedServer>, ScalewayBackendError> {
        if error.is_connect() || error.is_timeout() {
            if let Some(identity) = self.run_identity.as_ref()
                && let Some(reason) = self.work_stopped_reason()
            {
                let detail = error.to_string();
                return self
                    .recover_after_stop(
                        identity,
                        reason,
                        &super::reconcile_create::RecoveryTarget {
                            tag: recovery.tag,
                            scope: recovery.scope,
                            detail: &detail,
                        },
                    )
                    .await;
            }
            return Err(ScalewayBackendError::Provider {
                message: format!("Request: {error}"),
            });
        }
        super::reconcile_create::reconcile_created_server(
            self,
            self,
            super::reconcile_create::ReconcileTarget {
                tag: recovery.tag,
                scope: recovery.scope,
                run_identity: recovery.run_identity,
                detail: error.to_string(),
            },
        )
        .await
        .map(CreateReply::Reconciled)
    }

    /// Classifies a create response whose body could not be read completely.
    async fn classify_unreadable_create(
        &self,
        recovery: &CreateRecovery<'_>,
        unreadable: UnreadableCreate<'_>,
    ) -> Result<CreateReply<CreatedServer>, ScalewayBackendError> {
        let UnreadableCreate {
            status,
            body,
            error,
        } = unreadable;
        if status.is_success() && !body.is_empty() {
            // Bytes already received may name the server even though the
            // document is incomplete, so the identifier scan runs over them
            // and a named server is recorded and rolled back rather than
            // leaked. Only a success status proves the provider applied the
            // create; a non-success status is reconciled by tag like a
            // complete 5xx.
            return self
                .finish_interrupted_create_response(recovery, body, &error)
                .await
                .map(CreateReply::Reconciled);
        }
        if status.is_client_error() {
            // The provider made a definite refusal, but its body could not be
            // read. It is an unreadable rejection, not a rollback target, so
            // report a provider failure carrying the status and the read detail.
            return Err(Self::create_status_error(
                recovery.request,
                ProviderFailure {
                    status: status.as_u16(),
                    body: FailureBody::Unreadable(error),
                },
            ));
        }
        // A non-success status, or a success that carried no bytes, names no
        // allocation this client can address. The tag is the only correlation,
        // so reconcile rather than roll back an id taken from an error body.
        super::reconcile_create::reconcile_created_server(
            self,
            self,
            super::reconcile_create::ReconcileTarget {
                tag: recovery.tag,
                scope: recovery.scope,
                run_identity: recovery.run_identity,
                detail: error,
            },
        )
        .await
        .map(CreateReply::Reconciled)
    }

    /// Maps a create transport or non-2xx failure to the create error variant.
    pub(super) fn create_response_error(
        request: &InstanceRequest,
        error: ResponseError,
    ) -> ScalewayBackendError {
        match error {
            ResponseError::Transport(detail) => ScalewayBackendError::Provider {
                message: format!("Request: {detail}"),
            },
            ResponseError::Status(failure) => Self::create_status_error(request, failure),
        }
    }

    /// Maps a non-2xx create response, checking whether it names the instance
    /// type before falling back to a definite rejection.
    fn create_status_error(
        request: &InstanceRequest,
        failure: ProviderFailure,
    ) -> ScalewayBackendError {
        if failure
            .api_error()
            .is_some_and(|api| api.identifies_instance_type(request))
        {
            return ScalewayBackendError::InstanceTypeUnavailable {
                instance_type: request.instance_type.clone(),
                zone: request.zone.clone(),
            };
        }
        Self::create_rejection_error(failure)
    }

    /// Classifies a create rejection whose body was readable as `Rejected`,
    /// keeping an unreadable body as an uncertain provider failure.
    fn create_rejection_error(failure: ProviderFailure) -> ScalewayBackendError {
        if failure.readable_body().is_some() {
            ScalewayBackendError::Rejected {
                message: failure.render(),
            }
        } else {
            failure.into_provider()
        }
    }

    /// Maps a create response body to a server, a rejection, or a
    /// reconciliation attempt.
    async fn classify_create_response(
        &self,
        response: CreateResponse<'_>,
    ) -> Result<CreatedServer, ScalewayBackendError> {
        let CreateResponse {
            recovery,
            status,
            body,
        } = response;
        if status.is_success() {
            return self.finish_create_response(&recovery, body).await;
        }

        let text = String::from_utf8_lossy(body).into_owned();
        if status.is_client_error() {
            // A refusal is the only status that proves nothing was created.
            // The type classifier is consulted here, and only here, so a 5xx
            // body that happens to name the commercial type cannot bypass
            // reconciliation.
            return Err(Self::create_response_error(
                recovery.request,
                ResponseError::Status(ProviderFailure {
                    status: status.as_u16(),
                    body: FailureBody::Readable(text),
                }),
            ));
        }
        super::reconcile_create::reconcile_created_server(
            self,
            self,
            super::reconcile_create::ReconcileTarget {
                tag: recovery.tag,
                scope: recovery.scope,
                run_identity: recovery.run_identity,
                detail: text,
            },
        )
        .await
    }
}
