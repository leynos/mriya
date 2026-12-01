//! Decoding a create response and cleaning up an unreadable one.
//!
//! A 2xx response means the provider created a server even when its body
//! cannot be read. This module turns the body into either a server or a typed
//! failure, and performs the one side effect safety requires: deleting a
//! server whose identifier survived an otherwise unreadable body. Decoding is
//! pure, so every outcome can be tested without a provider.

use super::super::{ScalewayBackend, ScalewayBackendError, UnreadableCreateResponseDetails};
use crate::{
    backend::{InstanceHandle, InstanceRequest},
    scaleway::lifecycle::{
        create::{CreateServerResponse, CreatedServer},
        server_id::{created_server_id, is_usable_server_id},
    },
};

/// The result of reading a successful create response body.
#[derive(Debug)]
pub(in crate::scaleway) enum DecodedCreate {
    /// The body decoded into a server.
    Server(CreatedServer),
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
/// raw body still exposes. The caller performs the cleanup delete, which keeps
/// this function pure and lets every outcome be tested without a provider.
///
/// An identifier that is empty or only whitespace is reported as absent: a
/// delete aimed at it would address no server, so the body is treated as
/// naming nothing this client can clean up.
///
/// For example, a body carrying every expected field except one yields
/// `Unreadable` with its id, while a body that is not JSON at all yields
/// `Unreadable` without one.
pub(in crate::scaleway) fn decode_created_server(body: &[u8]) -> DecodedCreate {
    match serde_json::from_slice::<CreateServerResponse>(body) {
        Ok(parsed) => DecodedCreate::Server(parsed.server),
        Err(error) => DecodedCreate::Unreadable {
            id: created_server_id(body),
            message: error.to_string(),
        },
    }
}

impl ScalewayBackend {
    /// Deletes a server whose create response could not be decoded and
    /// returns the error to report.
    ///
    /// The delete is best-effort: the identifier came from a body this client
    /// could not fully read, and a failed delete must not hide the decoding
    /// failure. The returned error carries the identifier and zone as fields so
    /// a caller can still find the resource, and keeps the decoding failure as
    /// its source.
    ///
    /// For example, a readable body with an unreadable sibling field yields an
    /// error naming the identifier and the decoding reason.
    pub(in crate::scaleway) async fn clean_up_unreadable_create(
        &self,
        request: &InstanceRequest,
        id: &str,
        message: &str,
    ) -> ScalewayBackendError {
        let handle = InstanceHandle {
            id: id.to_owned(),
            zone: request.zone.clone(),
            boot_volume: None,
            provisioned: None,
        };
        let teardown_failure = self
            .delete_instance(&handle)
            .await
            .err()
            .map(|error| error.to_string());
        ScalewayBackendError::UnreadableCreateResponse(Box::new(UnreadableCreateResponseDetails {
            server_id: id.to_owned(),
            zone: request.zone.clone(),
            message: message.to_owned(),
            teardown_failure,
            source: Box::new(ScalewayBackendError::Provider {
                message: message.to_owned(),
            }),
        }))
    }

    /// Recovers a server identifier from the bytes received before a read
    /// failure, and cleans that server up.
    ///
    /// The bytes may be a truncated document rather than invalid JSON, which is
    /// why the identifier scan runs over them instead of a whole-document
    /// parse. Without a usable identifier there is nothing to address, so the
    /// server is reported as not cleaned up.
    pub(in crate::scaleway) async fn finish_interrupted_create_response(
        &self,
        request: &InstanceRequest,
        body: &[u8],
        error: &str,
    ) -> ScalewayBackendError {
        let Some(id) = created_server_id(body) else {
            return ScalewayBackendError::Provider {
                message: format!(
                    "the provider reported a successful create but its response body could not \
                     be read ({error}); no identifier was recovered from the {received} bytes \
                     read, so any server it created was not cleaned up",
                    received = body.len(),
                ),
            };
        };

        self.notify_lifecycle(
            &crate::bench::lifecycle::LifecycleEvent::AllocationUncertain {
                provider: String::from(crate::scaleway::backend_impl::PROVIDER_NAME),
                location: request.zone.clone(),
                reason: format!(
                    "instance {id} was created but its response was interrupted: {error}"
                ),
                resource_id: Some(id.clone()),
            },
        );
        self.clean_up_unreadable_create(request, &id, error).await
    }

    /// Turns a successful create response body into a server, cleaning up an
    /// unreadable one first.
    ///
    /// # Errors
    ///
    /// Returns the provider error for a body whose identifier could not be
    /// recovered, or [`ScalewayBackendError::UnreadableCreateResponse`] when an
    /// unreadable body named a server that was then deleted best-effort.
    ///
    /// For example, a well-formed body yields its server, while a body with an
    /// unreadable sibling field yields an error naming the recovered id.
    pub(in crate::scaleway) async fn finish_create_response(
        &self,
        request: &InstanceRequest,
        body: &[u8],
    ) -> Result<CreatedServer, ScalewayBackendError> {
        match decode_created_server(body) {
            // A decoded server with a blank identifier cannot be turned into a
            // handle: every later request would address a server that does not
            // exist, and the create would report success for a resource the
            // caller can never destroy. Treat it as unrecoverable instead.
            DecodedCreate::Server(server) if !is_usable_server_id(&server.id) => {
                Err(ScalewayBackendError::Provider {
                    message: String::from(
                        "created server response carried a blank or unusable id, so the server \
                         was not cleaned up and cannot be addressed",
                    ),
                })
            }
            DecodedCreate::Server(server) => Ok(server),
            DecodedCreate::Unreadable {
                id: Some(id),
                message,
            } => {
                // The provider created this server even though its body could
                // not be read. The delete below is best-effort and does not
                // confirm disappearance, so the allocation must stay visible
                // to a benchmark's residual record.
                self.notify_lifecycle(
                    &crate::bench::lifecycle::LifecycleEvent::AllocationUncertain {
                        provider: String::from(
                            crate::scaleway::backend_impl::PROVIDER_NAME,
                        ),
                        location: request.zone.clone(),
                        reason: format!(
                            "instance {id} was created but its response could not be read: {message}"
                        ),
                        resource_id: Some(id.clone()),
                    },
                );
                Err(self
                    .clean_up_unreadable_create(request, &id, &message)
                    .await)
            }
            DecodedCreate::Unreadable { id: None, message } => {
                Err(ScalewayBackendError::Provider {
                    message: format!(
                        "created server response could not be read ({message}) and its id \
                         could not be extracted, so the server was not cleaned up"
                    ),
                })
            }
        }
    }
}
