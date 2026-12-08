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
//! The response is decoded with a local model rather than the SDK's
//! `ScalewayInstance`. That type requires every volume entry to carry a
//! `name` and a numeric `size`, but an SBS root entry omits `name` and reports
//! `size: null`. The local model requires only the server fields lifecycle
//! decisions read, and keeps volume entries as raw JSON until a caller selects
//! the one it needs.

use std::collections::HashMap;

use scaleway_rs::ScalewayApiError;

pub(in crate::scaleway) use super::create_models::{
    CreateServerResponse,
    CreatedServer,
    CreatedVolume,
    reported_volume_type,
};
use super::{
    super::{ScalewayBackend, ScalewayBackendError},
    InstanceSnapshot,
    api::{Operation, classify_error, request_error},
    boot_capture::ResolvedBoot,
    create_request::{CreateBootVolume, CreateServerRequest},
};
use crate::{
    backend::InstanceRequest,
    ownership::{AllocationScope, AllocationTag, ResourceKind, ResourceLedger},
    scaleway::types::Zone,
};

/// One create reply: a received response, or a server found by reconciliation.
pub(in crate::scaleway) enum CreateReply<Server> {
    /// The provider answered; the body still needs classification.
    Received {
        /// HTTP status returned.
        status: reqwest::StatusCode,
        /// Response body bytes.
        body: Vec<u8>,
    },
    /// Reconciliation found the allocated server.
    Reconciled(Server),
}

/// A create-server response awaiting classification.
struct CreateResponse<'a> {
    /// The request that produced the response.
    request: &'a InstanceRequest,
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
        let url = self.instance_zone_url(&request.zone, "servers");
        let name = format!("mriya-{}", tag.suffix());
        let tags = Self::instance_tags(self.test_run_id.as_deref(), Some(tag.as_str()));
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

        let request_body = self
            .authorized(super::HTTP_CLIENT.post(&url))
            .json(&payload)
            .timeout(super::HTTP_TIMEOUT);
        let (status, body) = match self
            .create_server_response(request, request_body, ledger)
            .await?
        {
            CreateReply::Received { status, body } => (status, body),
            CreateReply::Reconciled(server) => return Ok(server),
        };

        self.classify_create_response(CreateResponse {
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
    async fn create_server_response(
        &self,
        request: &InstanceRequest,
        request_body: reqwest::RequestBuilder,
        ledger: &ResourceLedger,
    ) -> Result<CreateReply<CreatedServer>, ScalewayBackendError> {
        let tag = ledger.tag();
        let scope = ledger.scope();
        let response = match request_body.send().await {
            Ok(response) => response,
            Err(error) if error.is_connect() => {
                return Err(request_error(Operation("create server"), &error));
            }
            Err(error) => {
                return self
                    .reconcile_created_server(&tag, &scope, &error.to_string())
                    .await
                    .map(CreateReply::Reconciled);
            }
        };

        let status = response.status();
        let (body, read_error) = Self::read_body(response).await;
        match read_error {
            None => Ok(CreateReply::Received { status, body }),
            Some(error) if status.is_client_error() => Err(ScalewayBackendError::Rejected {
                message: classify_error(
                    Operation("create server"),
                    status,
                    format!("response body could not be read: {error}").as_bytes(),
                )
                .to_string(),
            }),
            Some(error) if !body.is_empty() => {
                // Bytes already received may name the server even though the
                // document is incomplete, so the identifier scan runs over
                // them and any named server is deleted rather than leaked.
                Err(self
                    .finish_interrupted_create_response(request, &body, &error)
                    .await)
            }
            Some(error) => {
                // No body arrived at all, so the tag is the only correlation.
                self.reconcile_created_server(&tag, &scope, &error)
                    .await
                    .map(CreateReply::Reconciled)
            }
        }
    }

    /// Reads a response body, keeping every byte received before a failure.
    ///
    /// `Response::bytes` discards whatever arrived before an interrupted read,
    /// which would lose a server identifier that had already been received. The
    /// chunk loop keeps those bytes and reports the failure separately.
    async fn read_body(mut response: reqwest::Response) -> (Vec<u8>, Option<String>) {
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => body.extend_from_slice(&chunk),
                Ok(None) => return (body, None),
                Err(error) => return (body, Some(error.to_string())),
            }
        }
    }

    /// Maps a create response body to a server, a rejection, or a
    /// reconciliation attempt.
    async fn classify_create_response(
        &self,
        response: CreateResponse<'_>,
    ) -> Result<CreatedServer, ScalewayBackendError> {
        let CreateResponse {
            request,
            tag,
            scope,
            status,
            body,
        } = response;
        if status.is_success() {
            return self.finish_create_response(request, body).await;
        }

        let text = String::from_utf8_lossy(body).into_owned();
        if let Ok(api_err) = serde_json::from_slice::<ScalewayApiError>(body)
            && Self::is_instance_type_error(&api_err, request)
        {
            return Err(ScalewayBackendError::InstanceTypeUnavailable {
                instance_type: request.instance_type.clone(),
                zone: request.zone.clone(),
            });
        }
        if status.is_client_error() {
            // The provider rejected the request outright, so nothing was
            // created and reconciliation would only burn calls.
            return Err(ScalewayBackendError::Rejected {
                message: classify_error(Operation("create server"), status, text.as_bytes())
                    .to_string(),
            });
        }
        self.reconcile_created_server(tag, scope, &text).await
    }

    /// Finds the server a lost create may have produced, or reports that its
    /// outcome is unknown.
    ///
    /// Reconciliation lists by the allocation tag, then re-reads the server
    /// through the ordinary instance endpoint so the caller receives the same
    /// shape a create response would have produced.
    async fn reconcile_created_server(
        &self,
        tag: &AllocationTag,
        scope: &AllocationScope,
        detail: &str,
    ) -> Result<CreatedServer, ScalewayBackendError> {
        match self.reconcile_server(tag, scope).await? {
            Some(server) => {
                let handle = crate::backend::InstanceHandle {
                    id: server.id,
                    zone: scope.zone.clone(),
                    boot_volume: None,
                };
                self.get_instance(&handle).await
            }
            None => Err(ScalewayBackendError::AllocationOutcomeUnknown {
                kind: ResourceKind::Server,
                tag: tag.as_str().to_owned(),
                zone: scope.zone.clone(),
                detail: detail.to_owned(),
            }),
        }
    }
}
