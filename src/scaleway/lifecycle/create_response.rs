//! Decoding a create response and settling an unreadable one honestly.
//!
//! A 2xx response means the provider created a server even when its body
//! cannot be read. This module turns the body into either a server or a typed
//! failure. When the body still names the server, that allocation is recorded
//! durably before any rollback; when it reported no usable root, the server
//! and the unproven-root marker are written together before the root lookup
//! awaits. The delete is verified with an identity-checked read, and a rollback
//! that cannot be verified leaves the outcome unknown. When no identifier
//! survived, the allocation is reconciled by its tag instead. Decoding itself
//! is pure, so every outcome can be tested without a provider.

use super::super::{ScalewayBackend, ScalewayBackendError, UnreadableCreateResponseDetails};
use crate::{
    backend::InstanceRequest,
    ownership::{AllocationScope, AllocationTag, ResourceKind, ResourceLedger, ResourceRef},
    scaleway::lifecycle::{
        create::{CreateServerResponse, CreatedServer},
        models::Presence,
        records::{persist_recovered_server, record_created_root},
        recovered_root::recover_root,
        server_id::{created_server_id, is_usable_server_id},
    },
};

/// The result of reading a successful create response body.
#[derive(Debug)]
pub(in crate::scaleway) enum DecodedCreate {
    /// The body decoded into a server.
    ///
    /// Boxed because the body model is much larger than the unreadable
    /// variant's identifier and message, and every caller immediately boxes or
    /// moves the decode result.
    Server(Box<CreatedServer>),
    /// The body did not decode; an identifier may still be recoverable.
    Unreadable {
        /// Identifier read from the raw body, when one could be found and used.
        id: Option<String>,
        /// Why the body did not decode.
        message: String,
    },
}

/// Decodes a successful create response without performing any I/O.
///
/// A 2xx response means the provider created a server even when the body
/// cannot be read, so this reports that failure with whatever identifier the
/// raw body still exposes. A caller records and cleans up the recovered
/// server, which keeps this function pure and lets every outcome be tested
/// without a provider.
///
/// An identifier that is empty or only whitespace is reported as absent: a
/// delete aimed at it would address no server, so the body is treated as
/// naming nothing this client can address and the create is reconciled by tag
/// instead.
///
/// For example, a body carrying every expected field except one yields
/// `Unreadable` with its id, while a body that is not JSON at all yields
/// `Unreadable` without one.
pub(in crate::scaleway) fn decode_created_server(body: &[u8]) -> DecodedCreate {
    match serde_json::from_slice::<CreateServerResponse>(body) {
        Ok(mut parsed) => {
            parsed.server.from_create_response = true;
            DecodedCreate::Server(Box::new(parsed.server))
        }
        Err(error) => DecodedCreate::Unreadable {
            id: created_server_id(body),
            message: error.to_string(),
        },
    }
}

/// Context shared by the create-response recovery paths.
///
/// Grouping the request, tag, scope, and ledger keeps each hand-off short and
/// makes the coordinates a recovered allocation is recorded under explicit.
#[derive(Clone, Copy)]
pub(in crate::scaleway) struct CreateRecovery<'a> {
    /// The request that produced the response.
    pub(in crate::scaleway) request: &'a InstanceRequest,
    /// Allocation tag used to reconcile an ambiguous outcome.
    pub(in crate::scaleway) tag: &'a AllocationTag,
    /// Scope used to reconcile an ambiguous outcome.
    pub(in crate::scaleway) scope: &'a AllocationScope,
    /// Ledger that durably records a recovered allocation.
    pub(in crate::scaleway) ledger: &'a ResourceLedger,
}

/// Rebuilds as much of an unreadable server as the body still exposes.
///
/// The full model failed to decode, but a body that is valid JSON may still
/// carry a public address and a volume map whose entries the recording path
/// understands. A truncated body yields only the identifier: there is nothing
/// else this client can honestly claim the provider reported.
fn recovered_server(body: &[u8], id: &str) -> CreatedServer {
    let fallback = CreatedServer {
        id: id.to_owned(),
        zone: String::new(),
        project: String::new(),
        state: String::new(),
        allowed_actions: Vec::new(),
        public_ip: None,
        public_ips: Vec::new(),
        volumes: None,
        from_create_response: true,
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return fallback;
    };
    let Some(server) = value.get("server").and_then(serde_json::Value::as_object) else {
        return fallback;
    };
    CreatedServer {
        id: id.to_owned(),
        zone: String::new(),
        project: String::new(),
        state: server
            .get("state")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        allowed_actions: Vec::new(),
        public_ip: server
            .get("public_ip")
            .and_then(|raw| serde_json::from_value(raw.clone()).ok()),
        public_ips: server
            .get("public_ips")
            .and_then(|raw| serde_json::from_value(raw.clone()).ok())
            .unwrap_or_default(),
        volumes: server
            .get("volumes")
            .and_then(|raw| serde_json::from_value(raw.clone()).ok()),
        from_create_response: true,
    }
}

impl ScalewayBackend {
    /// Records a recovered server and rolls its allocation back.
    ///
    /// The identifier came from a body this client could not fully read, so it
    /// is recorded durably before any delete: a rollback that fails then still
    /// leaves recovery an identifier to act on. The delete is followed by an
    /// identity-checked presence read, and only a confirmed absence settles
    /// the outcome.
    ///
    /// # Returns
    ///
    /// [`ScalewayBackendError::UnreadableCreateResponse`] when the server was
    /// recorded and its absence verified, or
    /// [`ScalewayBackendError::AllocationOutcomeUnknown`] when recording or
    /// verification could not settle it.
    ///
    /// For example, a readable body with an unreadable sibling field yields an
    /// error naming the identifier and the decoding reason.
    pub(in crate::scaleway) async fn clean_up_unreadable_create(
        &self,
        recovery: &CreateRecovery<'_>,
        server: &CreatedServer,
        message: &str,
    ) -> ScalewayBackendError {
        let (zone, id) = match self.record_recovered_root(recovery, server, message).await {
            Ok(recorded) => recorded,
            Err(error) => return error,
        };

        let resource = ResourceRef::server(&id, &zone);
        if let Err(error) = self.delete_server(&resource).await
            && !matches!(error, ScalewayBackendError::NotFound { .. })
        {
            return recovered_unknown(
                recovery.ledger,
                &zone,
                format!("{message}; the rollback delete failed: {error}"),
            );
        }

        match self
            .server_presence(&resource, &recovery.ledger.scope().project_id)
            .await
        {
            Ok(Presence::ConfirmedAbsent) => ScalewayBackendError::UnreadableCreateResponse(
                Box::new(UnreadableCreateResponseDetails {
                    server_id: id,
                    zone,
                    message: message.to_owned(),
                    teardown_failure: None,
                    source: Box::new(ScalewayBackendError::Provider {
                        message: message.to_owned(),
                    }),
                }),
            ),
            Ok(Presence::Present(_)) => recovered_unknown(
                recovery.ledger,
                &zone,
                format!("{message}; server {id} is still present after the rollback delete"),
            ),
            Err(error) => recovered_unknown(
                recovery.ledger,
                &zone,
                format!("{message}; the rollback delete could not be verified: {error}"),
            ),
        }
    }

    /// Records a recovered server, discovers and records its root, and
    /// returns the zone and identifier to roll back.
    ///
    /// The server is persisted before the root lookup awaits. When the
    /// recovered response reported no usable root, the unproven-root marker is
    /// part of that same snapshot, so cancelling the lookup cannot leave the
    /// server recorded without the protection that blocks its deletion.
    async fn record_recovered_root(
        &self,
        recovery: &CreateRecovery<'_>,
        server: &CreatedServer,
        message: &str,
    ) -> Result<(String, String), ScalewayBackendError> {
        let zone = recovery.request.zone.clone();
        let id = server.id.clone();
        let scope = recovery.ledger.scope();
        if let Err(error) = persist_recovered_server(server, &scope.zone, recovery.ledger) {
            return Err(recovered_unknown(
                recovery.ledger,
                &zone,
                format!("{message}; the recovered server {id} could not be recorded: {error}"),
            ));
        }
        let root = match recover_root(self, &scope, server).await {
            Ok(root) => root,
            Err(error) => {
                return Err(recovered_unknown(
                    recovery.ledger,
                    &zone,
                    format!(
                        "{message}; the recovered server {id} root could not be discovered: \
                         {error}"
                    ),
                ));
            }
        };
        if let Err(error) = record_created_root(root, &scope.zone, recovery.ledger) {
            return Err(recovered_unknown(
                recovery.ledger,
                &zone,
                format!("{message}; the recovered server {id} root could not be recorded: {error}"),
            ));
        }
        Ok((zone, id))
    }

    /// Recovers a server identifier from the bytes received before a read
    /// failure, records it, and rolls it back.
    ///
    /// The bytes may be a truncated document rather than invalid JSON, which is
    /// why the identifier scan runs over them instead of a whole-document
    /// parse. Without a usable identifier there is nothing to address, so the
    /// create is reconciled by its allocation tag.
    pub(in crate::scaleway) async fn finish_interrupted_create_response(
        &self,
        recovery: &CreateRecovery<'_>,
        body: &[u8],
        error: &str,
    ) -> Result<CreatedServer, ScalewayBackendError> {
        let Some(id) = created_server_id(body) else {
            return super::reconcile_create::reconcile_created_server(
                self,
                self,
                super::reconcile_create::ReconcileTarget {
                    tag: recovery.tag,
                    scope: recovery.scope,
                    detail: format!(
                        "the provider reported a successful create but its response body could \
                         not be read ({error}); no identifier was recovered from the {received} \
                         bytes read",
                        received = body.len(),
                    ),
                },
            )
            .await;
        };

        self.notify_lifecycle(
            &crate::bench::lifecycle::LifecycleEvent::AllocationUncertain {
                provider: String::from(crate::scaleway::backend_impl::PROVIDER_NAME),
                location: recovery.request.zone.clone(),
                reason: format!(
                    "instance {id} was created but its response was interrupted: {error}"
                ),
                resource_id: Some(id.clone()),
            },
        );
        let server = recovered_server(body, &id);
        Err(self
            .clean_up_unreadable_create(recovery, &server, error)
            .await)
    }

    /// Turns a successful create response body into a server, settling an
    /// unreadable one first.
    ///
    /// A body whose server identifier is unusable cannot name the server, so
    /// it is reconciled by tag: the create may well have been applied.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::UnreadableCreateResponse`] when an
    /// unreadable body named a server that was recorded and verified gone, and
    /// [`ScalewayBackendError::AllocationOutcomeUnknown`] when the body could
    /// not be settled, including when a recovered identifier's rollback was
    /// refused or could not be verified.
    ///
    /// For example, a well-formed body yields its server, while a body with an
    /// unreadable sibling field yields an error naming the recovered id.
    pub(in crate::scaleway) async fn finish_create_response(
        &self,
        recovery: &CreateRecovery<'_>,
        body: &[u8],
    ) -> Result<CreatedServer, ScalewayBackendError> {
        match decode_created_server(body) {
            // A decoded server with a blank or unsafe identifier cannot be
            // turned into a handle: every later request would address a server
            // that does not exist. The tag is the only durable correlation, so
            // reconcile instead of reporting a resource the caller can never
            // destroy.
            DecodedCreate::Server(server) if !is_usable_server_id(&server.id) => {
                super::reconcile_create::reconcile_created_server(
                    self,
                    self,
                    super::reconcile_create::ReconcileTarget {
                        tag: recovery.tag,
                        scope: recovery.scope,
                        detail: String::from(
                            "created server response carried a blank or unusable id",
                        ),
                    },
                )
                .await
            }
            DecodedCreate::Server(server) => Ok(*server),
            DecodedCreate::Unreadable {
                id: Some(id),
                message,
            } => {
                // The provider created this server even though its body could
                // not be read. Recording it before the rollback keeps the
                // allocation visible to cleanup and to a benchmark's residual
                // record.
                self.notify_lifecycle(
                    &crate::bench::lifecycle::LifecycleEvent::AllocationUncertain {
                        provider: String::from(
                            crate::scaleway::backend_impl::PROVIDER_NAME,
                        ),
                        location: recovery.request.zone.clone(),
                        reason: format!(
                            "instance {id} was created but its response could not be read: {message}"
                        ),
                        resource_id: Some(id.clone()),
                    },
                );
                let server = recovered_server(body, &id);
                Err(self
                    .clean_up_unreadable_create(recovery, &server, &message)
                    .await)
            }
            DecodedCreate::Unreadable { id: None, message } => {
                super::reconcile_create::reconcile_created_server(
                    self,
                    self,
                    super::reconcile_create::ReconcileTarget {
                        tag: recovery.tag,
                        scope: recovery.scope,
                        detail: format!(
                            "created server response could not be read ({message}) and its id \
                         could not be extracted"
                        ),
                    },
                )
                .await
            }
        }
    }
}

/// Builds an unknown-outcome error for a recovery that could not be settled.
///
/// The caller reports the uncertain allocation event when it finds the
/// identifier; this helper only names the tag recovery must reconcile.
fn recovered_unknown(ledger: &ResourceLedger, zone: &str, detail: String) -> ScalewayBackendError {
    // The recovered allocation may still exist, so the journal must stay
    // unresolved even when the caller is not `Backend::create`. The in-flight
    // marker remains set, so a failed write is a warning beside the returned
    // error while recovery still reconciles the tag.
    ledger.mark_outcome_unknown_tolerant();
    ScalewayBackendError::AllocationOutcomeUnknown {
        kind: ResourceKind::Server,
        tag: ledger.tag().as_str().to_owned(),
        zone: zone.to_owned(),
        detail,
    }
}
