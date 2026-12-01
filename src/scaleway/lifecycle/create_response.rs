//! Decoding a create response and cleaning up an unreadable one.
//!
//! A 2xx response means the provider created a server even when its body
//! cannot be read. This module turns the body into either a server or a typed
//! failure, and performs the one side effect safety requires: deleting a
//! server whose identifier survived an otherwise unreadable body. Decoding is
//! pure, so every outcome can be tested without a provider.

use super::super::{ScalewayBackend, ScalewayBackendError};
use crate::{
    backend::{InstanceHandle, InstanceRequest},
    scaleway::lifecycle::created_server::{CreateServerResponse, CreatedServer},
    teardown::append_teardown_note,
};

/// The result of reading a successful create response body.
#[derive(Debug)]
pub(in crate::scaleway) enum DecodedCreate {
    /// The body decoded into a server.
    Server(CreatedServer),
    /// The body did not decode; an identifier may still be recoverable.
    Unreadable {
        /// Identifier read from the raw body, when one could be found.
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
    /// failure. The returned error preserves that failure as its source.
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
        let teardown = self.delete_instance(&handle).await.err();
        ScalewayBackendError::CreateCleanupFailed {
            message: append_teardown_note(
                format!("created server {id} response could not be read: {message}"),
                teardown.as_ref(),
            ),
            source: Box::new(ScalewayBackendError::Provider {
                message: message.to_owned(),
            }),
        }
    }

    /// Turns a successful create response body into a server, cleaning up an
    /// unreadable one first.
    ///
    /// # Errors
    ///
    /// Returns the provider error for a body whose identifier could not be
    /// recovered, or the cleanup failure when an unreadable body named a server
    /// that was then deleted.
    ///
    /// For example, a well-formed body yields its server, while a body with an
    /// unreadable sibling field yields a cleanup failure naming the id.
    pub(in crate::scaleway) async fn finish_create_response(
        &self,
        request: &InstanceRequest,
        body: &[u8],
    ) -> Result<CreatedServer, ScalewayBackendError> {
        match decode_created_server(body) {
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

/// Reads `server.id` from a create response body, even when the rest of it is
/// not decodable.
///
/// For example, a body carrying every expected field except one yields the
/// identifier, while a body that is not JSON at all yields `None`.
fn created_server_id(body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    value
        .pointer("/server/id")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}
