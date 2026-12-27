//! Tag-based resource sweep and boot-volume removal for the janitor.
//!
//! The sweep deletes the servers and Block Storage volumes carrying the test
//! run's tag. The root volume of a tagged server carries no tag of its own, so
//! its identifier is recorded before the server is deleted. A failed server
//! delete must not discard that identifier: the sweep still attempts every
//! recorded root and reports each one that remains.

use super::{
    Janitor,
    JanitorError,
    ScwServer,
    ScwVolume,
    SweepSummary,
    has_tag,
    types::boot_volume_zone,
};
use crate::sync::{CommandOutput, CommandRunner};

/// The list, delete and identifier operations for one resource kind.
struct TaggedOperations<T, R: CommandRunner> {
    /// Lists resources carrying the tag.
    list: fn(&Janitor<R>, &str) -> Result<Vec<T>, JanitorError>,
    /// Deletes one resource.
    delete: fn(&Janitor<R>, &T) -> Result<CommandOutput, JanitorError>,
    /// Returns the identifier an operator can act on.
    identifier: fn(&T) -> String,
}

impl<R: CommandRunner> Janitor<R> {
    /// Performs the test-run tag sweep.
    ///
    /// The sweep is ordered: servers are listed once and deleted first (waiting
    /// for deletion), each tagged server's untagged root volume is removed next,
    /// and tagged volumes are deleted last. The command fails if any tagged
    /// resource or recorded root volume remains at the end.
    ///
    /// The first failure is reported, but a failed server delete does not skip
    /// the recorded roots: the untagged volume has no other path back into a
    /// later sweep.
    ///
    /// # Errors
    ///
    /// Returns [`JanitorError`] when `scw` fails, output cannot be parsed, or
    /// resources remain after deletion attempts.
    pub(super) fn sweep_test_run(&self) -> Result<SweepSummary, JanitorError> {
        let tag = self.config.test_run_tag();
        if self.config.dry_run {
            let servers = self.list_tagged_servers(&tag)?;
            // The listing still runs so a failing `scw` call surfaces, and its
            // length is reported so the dry run names matching volumes too.
            let volumes = self.list_tagged_volumes(&tag)?;
            return Ok(SweepSummary {
                matched_servers: servers.len(),
                matched_volumes: volumes.len(),
                dry_run: true,
                ..SweepSummary::default()
            });
        }
        let servers = self.list_tagged_servers(&tag)?;
        // A tagged server's root volume can be the retained cache this sweep
        // must never delete, so the exclusion applies before the roots are
        // deleted or verified, not only to the tagged volume listing.
        let boot_volumes = Self::boot_volume_refs(&servers)
            .into_iter()
            .filter(|(id, ..)| !self.is_excluded_volume(id))
            .collect::<Vec<_>>();
        let mut first_error = None;

        let deleted_servers = match self.delete_listed(&tag, &servers, &Self::server_operations()) {
            Ok(deleted) => deleted,
            Err(error) => {
                first_error.get_or_insert(error);
                0
            }
        };

        // Every recorded root is attempted even when its server could not be
        // deleted: nothing else can reach the untagged volume.
        if let Err(error) = self.delete_boot_volumes(&boot_volumes, &mut first_error) {
            first_error.get_or_insert(error);
        }

        let deleted_volumes = match self.delete_tagged(&tag, &Self::volume_operations()) {
            Ok(deleted) => deleted,
            Err(error) => {
                first_error.get_or_insert(error);
                0
            }
        };
        if let Err(error) = self.ensure_no_remaining(&tag) {
            first_error.get_or_insert(error);
        }

        if let Some(error) = first_error {
            return Err(error);
        }
        Ok(SweepSummary {
            deleted_servers,
            deleted_volumes,
            ..SweepSummary::default()
        })
    }

    /// Returns the tagged operations for servers.
    fn server_operations() -> TaggedOperations<ScwServer, R> {
        TaggedOperations {
            list: Self::list_tagged_servers,
            delete: Self::delete_server,
            identifier: |server| format!("{}@{}", server.id, server.zone),
        }
    }

    /// Returns the tagged operations for Block Storage volumes.
    fn volume_operations() -> TaggedOperations<ScwVolume, R> {
        TaggedOperations {
            list: Self::list_tagged_volumes,
            delete: Self::delete_volume,
            identifier: |volume| format!("{}@{}", volume.id, volume.zone),
        }
    }

    /// Returns every identifier a fresh listing still reports.
    fn remaining_ids<T>(&self, tag: &str, operations: &TaggedOperations<T, R>) -> Vec<String> {
        (operations.list)(self, tag).map_or_else(
            |_| Vec::new(),
            |items| items.iter().map(operations.identifier).collect(),
        )
    }

    /// Lists items with `list` and deletes each with `delete`, returning how many
    /// were found.
    fn delete_tagged<T>(
        &self,
        tag: &str,
        operations: &TaggedOperations<T, R>,
    ) -> Result<usize, JanitorError> {
        let items = (operations.list)(self, tag)?;
        self.delete_listed(tag, &items, operations)
    }

    /// Deletes each item in `items`, returning how many were given.
    ///
    /// The first failure aborts this collection's deletion, leaving later items
    /// undeleted; the caller decides whether another collection is still worth
    /// attempting.
    fn delete_listed<T>(
        &self,
        tag: &str,
        items: &[T],
        operations: &TaggedOperations<T, R>,
    ) -> Result<usize, JanitorError> {
        for item in items {
            if let Err(err) = (operations.delete)(self, item) {
                // List again so every item that deletion did not reach is named,
                // not only the one whose delete call failed.
                // Start from the whole listing: a failed re-list must not lose
                // the items after the failed deletion.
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
    fn ensure_no_remaining(&self, tag: &str) -> Result<(), JanitorError> {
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

    /// Lists all servers in the project, keeping those carrying `tag`.
    fn list_tagged_servers(&self, tag: &str) -> Result<Vec<ScwServer>, JanitorError> {
        Ok(self
            .list_servers()?
            .into_iter()
            .filter(|srv| has_tag(&srv.tags, tag))
            .collect())
    }

    /// Lists all volumes in the project, keeping those carrying `tag`.
    fn list_tagged_volumes(&self, tag: &str) -> Result<Vec<ScwVolume>, JanitorError> {
        Ok(self
            .list_volumes()?
            .into_iter()
            .filter(|vol| has_tag(&vol.tags, tag))
            .filter(|vol| !self.is_excluded_volume(&vol.id))
            .collect())
    }

    /// Reports whether `id` names the retained volume every sweep must protect.
    fn is_excluded_volume(&self, id: &str) -> bool {
        self.config.excluded_volume_id.as_deref() == Some(id)
    }

    /// Returns `(id, zone, is_block_storage)` for each server's root volume.
    ///
    /// An attached volume lives in the server's zone, so that zone is used when
    /// the volume object omits its own. The family is kept because an SBS root
    /// is invisible to the Instances API inventory and must be deleted through
    /// the Block Storage path.
    pub(super) fn boot_volume_refs(servers: &[ScwServer]) -> Vec<(String, String, bool)> {
        servers
            .iter()
            .filter_map(|server| {
                server.volumes.get("0").map(|volume| {
                    (
                        volume.id.clone(),
                        boot_volume_zone(volume, server),
                        volume.is_block_storage(),
                    )
                })
            })
            .collect()
    }

    /// Deletes any recorded boot volume the provider still has.
    ///
    /// The root volume is often removed with its server, so each identifier is
    /// checked against the project's Instance volumes first; only a volume that
    /// still exists is deleted. A failure here is reported, because the
    /// untagged volume has no other path back into a later sweep.
    pub(super) fn delete_boot_volumes(
        &self,
        boot_volumes: &[(String, String, bool)],
        first_error: &mut Option<JanitorError>,
    ) -> Result<(), JanitorError> {
        // The recorded zone is only used for the residual message; deletion
        // sends the zone the provider reports for the volume.
        if boot_volumes.is_empty() {
            return Ok(());
        }
        self.delete_recorded_roots(boot_volumes, first_error)?;
        let leftovers = self.remaining_roots(boot_volumes)?;
        if leftovers.is_empty() {
            return Ok(());
        }
        let message = format!("boot volumes remaining: [{}]", leftovers.join(", "));
        Err(JanitorError::NotClean {
            resource_ids: leftovers,
            message,
        })
    }

    /// Deletes every recorded root the provider still reports.
    ///
    /// A failed deletion is collected so one failure cannot hide the others;
    /// the caller reports the survivors afterwards.
    fn delete_recorded_roots(
        &self,
        boot_volumes: &[(String, String, bool)],
        first_error: &mut Option<JanitorError>,
    ) -> Result<(), JanitorError> {
        let instance = self.list_instance_volumes()?;
        let block = self.list_volumes()?;
        for (id, _zone, is_block) in boot_volumes {
            let Some(volume) = find_root(&instance, &block, id, *is_block) else {
                continue;
            };
            let deleted = if *is_block {
                self.delete_volume(volume)
            } else {
                self.delete_instance_volume(volume)
            };
            if let Err(error) = deleted {
                first_error.get_or_insert(error);
            }
        }
        Ok(())
    }

    /// Returns the recorded roots that are still present, as `id@zone`.
    fn remaining_roots(
        &self,
        boot_volumes: &[(String, String, bool)],
    ) -> Result<Vec<String>, JanitorError> {
        let instance = self.list_instance_volumes()?;
        let block = self.list_volumes()?;
        Ok(boot_volumes
            .iter()
            .filter(|(id, _, is_block)| find_root(&instance, &block, id, *is_block).is_some())
            .map(|(id, zone, _)| format!("{id}@{zone}"))
            .collect())
    }
}

/// Finds a recorded root in the inventory that owns its API family.
fn find_root<'a>(
    instance: &'a [ScwVolume],
    block: &'a [ScwVolume],
    id: &str,
    is_block: bool,
) -> Option<&'a ScwVolume> {
    let inventory = if is_block { block } else { instance };
    inventory.iter().find(|volume| volume.id == id)
}
