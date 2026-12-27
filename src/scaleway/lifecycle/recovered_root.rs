//! Root classification for a create response that could not be read.
//!
//! Only the create response itself supplies create-time root evidence. When a
//! 2xx create body is truncated, or its attachment map is omitted or
//! malformed, the body may still name the server while carrying no usable root
//! volume. Deleting that server would lose the only route to its root if the
//! provider keeps the volume after the server is removed. A refreshed teardown
//! map shows the server's current attachments, not what the provider allocated
//! at create time: a replacement volume in slot zero must never be recorded as
//! the owned root. This module therefore re-reads the server to confirm it is
//! present and reports that the create-time root remains unproven, so the
//! caller leaves the allocation unresolved and the server route intact.

use crate::{
    ownership::{AllocationScope, ResourceRef},
    scaleway::{
        RunIdentity,
        lifecycle::{
            CreatedServer,
            records::{CreatedRoot, created_root},
        },
        ports::ProviderReads,
    },
};

/// Classifies the root of a recovered create response, or reports that its
/// identity is unproven.
///
/// A create response that reported a root volume is classified directly, so a
/// readable create-time root keeps its identifier and family. A production run
/// whose recovered server carries its exact tag pair may recover its current
/// root through the tagged-server relationship; the caller then records and
/// tags that root before deletion. Without either evidence, the server is read
/// through the identity- and scope-checked teardown endpoint only to confirm
/// its route, and the result is an error whether the refreshed map is empty or
/// names another volume. The caller then keeps the server and leaves the
/// allocation unresolved instead of deleting a server whose original root
/// cannot be recorded.
///
/// # Errors
///
/// Returns a diagnostic when the create response did not report a root volume,
/// including when the teardown read cannot confirm the server or its refreshed
/// attachment map is empty or names a volume that cannot be proven to be the
/// create-time root.
pub(in crate::scaleway) async fn recover_root<R: ProviderReads>(
    reads: &R,
    scope: &AllocationScope,
    server: &CreatedServer,
    identity: Option<&RunIdentity>,
) -> Result<CreatedRoot, String> {
    if server.reported_root_volume().is_some()
        || identity.is_some_and(|run_identity| server.has_production_identity(run_identity))
    {
        return Ok(created_root(reads, scope, server, identity).await);
    }
    let resource = ResourceRef::server(&server.id, &scope.zone);
    let (observed, volumes) = reads
        .get_server_for_teardown(&resource, &scope.project_id)
        .await
        .map_err(|error| {
            format!(
                "the create-time root volume was not reported for server {id} and the \
                 teardown read failed: {error}",
                id = server.id
            )
        })?;
    let observation = if volumes.is_empty() {
        "the refreshed attachment map is empty"
    } else {
        "the refreshed attachment map cannot prove the create-time root"
    };
    Err(format!(
        "the create-time root volume was not reported for server {id}: {observation}",
        id = observed.id
    ))
}
