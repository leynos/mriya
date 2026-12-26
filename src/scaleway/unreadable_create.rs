//! Details of a successful create response that could not be decoded.
//!
//! Kept apart from [`ScalewayBackendError`](super::ScalewayBackendError) so the
//! error enum stays small enough to travel by value through every backend
//! result, following the other boxed detail types.

use thiserror::Error;

use super::ScalewayBackendError;

/// The allocation identity and decoding failure of an unreadable create
/// response.
///
/// The identifier and zone are carried structurally because the message is the
/// only other record of a resource that may still be billing. The recovered
/// server is recorded durably before the rollback; `teardown_failure` records a
/// delete or verification that did not settle the outcome, and is `None` for a
/// verified rollback. `source` keeps the decoding failure so a caller can still
/// classify it.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
#[error(
    "created server {server_id} in zone {zone} response could not be read: {message}{}",
    teardown_note(teardown_failure.as_deref())
)]
pub struct UnreadableCreateResponseDetails {
    /// Identifier recovered from the response, which the cleanup delete
    /// targeted.
    pub server_id: String,
    /// Zone the server was requested in.
    pub zone: String,
    /// Why the response did not decode.
    pub message: String,
    /// Teardown failure, when the rollback could not be verified.
    pub teardown_failure: Option<String>,
    /// The decoding failure, kept so callers can still classify it.
    #[source]
    pub source: Box<ScalewayBackendError>,
}

/// Renders the teardown outcome as a suffix, or nothing when the delete was
/// accepted.
fn teardown_note(failure: Option<&str>) -> String {
    failure.map_or_else(String::new, |reason| {
        format!(" (teardown also failed: {reason})")
    })
}
