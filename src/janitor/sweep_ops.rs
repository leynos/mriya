//! Sweep bookkeeping helpers for the Scaleway janitor.
//!
//! These helpers keep the main sweep flow readable: they merge pre-listed
//! volumes into a server-deletion failure, list the remaining resources for a
//! failed delete, and assemble the final `NotClean` report.

use super::{Janitor, JanitorError, ScwVolume, TaggedOperations};
use crate::sync::CommandRunner;

impl<R: CommandRunner> Janitor<R> {
    /// Adds the pre-listed volumes to a server-deletion failure.
    ///
    /// The server failure stops the sweep before the volume batch, so every
    /// non-excluded tagged volume still exists and belongs in the error's
    /// `resource_ids`. The server failure remains the reported cause.
    pub(super) fn with_listed_volumes(
        &self,
        error: JanitorError,
        volumes: &[ScwVolume],
    ) -> JanitorError {
        let JanitorError::DeleteFailed {
            mut resource_ids,
            message,
        } = error
        else {
            return error;
        };
        resource_ids.extend(
            volumes
                .iter()
                .map(|volume| format!("{}@{}", volume.id, volume.zone)),
        );
        resource_ids.sort();
        resource_ids.dedup();
        JanitorError::DeleteFailed {
            resource_ids,
            message,
        }
    }

    /// Returns every identifier a fresh listing still reports.
    fn remaining_ids<T>(&self, tag: &str, operations: &TaggedOperations<T, R>) -> Vec<String> {
        (operations.list)(self, tag).map_or_else(
            |_| Vec::new(),
            |items| items.iter().map(operations.identifier).collect(),
        )
    }

    /// Deletes every item in `items`, returning how many were listed.
    ///
    /// The first failure aborts the sweep, leaving later items undeleted.
    pub(super) fn delete_each<T>(
        &self,
        tag: &str,
        items: &[T],
        operations: &TaggedOperations<T, R>,
    ) -> Result<usize, JanitorError> {
        for item in items {
            if let Err(err) = (operations.delete)(self, item) {
                // List again so every item that deletion did not reach is named,
                // not only the one whose delete call failed. Start from the
                // whole listing: a failed re-list must not lose the items after
                // the failed deletion.
                let mut resource_ids: Vec<String> =
                    items.iter().map(operations.identifier).collect();
                resource_ids.extend(self.remaining_ids(tag, operations));
                resource_ids.sort();
                resource_ids.dedup();
                return Err(JanitorError::DeleteFailed {
                    resource_ids,
                    message: err.to_string(),
                });
            }
        }
        Ok(items.len())
    }

    /// Re-lists tagged servers and volumes and fails with `NotClean` if any
    /// remain.
    ///
    /// The message names up to five of each as `id@zone`.
    pub(super) fn ensure_no_remaining(&self, tag: &str) -> Result<(), JanitorError> {
        const MAX_ITEMS_TO_SHOW: usize = 5;

        let remaining_servers = self.list_tagged_servers(tag)?;
        let remaining_volumes = self.list_tagged_volumes(tag)?;

        if remaining_servers.is_empty() && remaining_volumes.is_empty() {
            return Ok(());
        }

        let remaining_server_ids = remaining_servers
            .iter()
            .take(MAX_ITEMS_TO_SHOW)
            .map(|srv| format!("{}@{}", srv.id, srv.zone))
            .collect::<Vec<_>>()
            .join(", ");
        let remaining_volume_ids = remaining_volumes
            .iter()
            .take(MAX_ITEMS_TO_SHOW)
            .map(|vol| format!("{}@{}", vol.id, vol.zone))
            .collect::<Vec<_>>()
            .join(", ");

        let resource_ids = remaining_servers
            .iter()
            .map(|server| format!("{}@{}", server.id, server.zone))
            .chain(
                remaining_volumes
                    .iter()
                    .map(|volume| format!("{}@{}", volume.id, volume.zone)),
            )
            .collect();
        let message = format!(
            "servers remaining: {} [{}], volumes remaining: {} [{}] (showing up to {} of each)",
            remaining_servers.len(),
            remaining_server_ids,
            remaining_volumes.len(),
            remaining_volume_ids,
            MAX_ITEMS_TO_SHOW
        );
        Err(JanitorError::NotClean {
            resource_ids,
            message,
        })
    }
}
