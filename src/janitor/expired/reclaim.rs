//! Reclaiming roots and orphan volumes after the server phase.
//!
//! Kept apart from the sweep so the selection rules — recorded roots, tagged
//! orphans and survivor attachments — read as one policy.

use std::collections::{BTreeMap, BTreeSet};

use super::{
    Janitor,
    JanitorError,
    ScwServer,
    ScwVolume,
    expiry_second,
    run_tag,
    server_label,
    summary::SweepFailure,
    volume_label,
};
use crate::{janitor::has_tag, sync::CommandRunner};

/// The root map and survivor inventory one reclamation pass consults.
pub(super) struct ReclaimContext<'a> {
    /// Roots this sweep recorded after a successful server delete.
    pub(super) roots: &'a BTreeMap<String, Option<String>>,
    /// Volumes attached to the servers that survived.
    pub(super) attached: &'a BTreeSet<String>,
    /// Whether every survivor's inventory could be read.
    pub(super) attachments_known: bool,
    /// Sweep time, used to select expired orphans.
    pub(super) now_unix_seconds: u64,
}

/// Which provider listing reported a root volume.
#[derive(Clone, Copy)]
enum RootKind {
    /// An instance (local) volume.
    Local,
    /// A Block Storage volume.
    Block,
}

impl<R: CommandRunner> Janitor<R> {
    /// Deletes recorded roots and previously tagged orphan roots, then reports
    /// whatever is still present.
    ///
    /// A root that survives the server delete was tagged before the server was
    /// deleted, so a later sweep that lists volumes can still find it. The
    /// same listing also reclaims volumes that an earlier sweep tagged but
    /// could not delete. The configured excluded volume is never selected.
    pub(super) fn reclaim_and_report(
        &self,
        context: &ReclaimContext<'_>,
        inventory_failures: &[SweepFailure],
    ) -> Result<(Vec<SweepFailure>, usize, usize), JanitorError> {
        let local = self.list_instance_volumes()?;
        let block = self.list_volumes()?;
        let targets = local
            .iter()
            .map(|volume| (RootKind::Local, volume))
            .chain(block.iter().map(|volume| (RootKind::Block, volume)))
            .filter(|(_, volume)| self.is_reclaimable(context, volume))
            .collect::<Vec<_>>();
        if targets.is_empty() {
            // An unreadable inventory still has to fail the sweep, even when
            // there is nothing this pass can safely delete.
            return Ok((inventory_failures.to_vec(), 0, 0));
        }

        let mut failures = inventory_failures.to_vec();
        let mut deleted_volumes = 0;
        for (kind, volume) in &targets {
            let deleted = match kind {
                RootKind::Local => self.delete_instance_volume(volume),
                RootKind::Block => self.delete_volume(volume),
            };
            match deleted {
                Ok(_) => deleted_volumes += 1,
                Err(err) => failures.push(SweepFailure {
                    resource: Some(volume_label(volume)),
                    message: format!(
                        "{} (run {}): could not delete the residual root: {err}",
                        volume_label(volume),
                        owning_run(context.roots, volume)
                    ),
                }),
            }
        }

        // Re-list so the result describes what is present now, not what was
        // present before the delete requests.
        let after_local = self.list_instance_volumes()?;
        let after_block = self.list_volumes()?;
        let mut remaining = after_local
            .iter()
            .chain(after_block.iter())
            .filter(|volume| self.is_reclaimable(context, volume))
            .map(|volume| {
                let run = owning_run(context.roots, volume);
                SweepFailure {
                    resource: Some(volume_label(volume)),
                    message: format!("{} (run {run})", volume_label(volume)),
                }
            })
            .collect::<Vec<_>>();
        remaining.append(&mut failures);
        Ok((remaining, targets.len(), deleted_volumes))
    }

    /// Reports whether one listed volume belongs to this sweep and may be
    /// deleted, honouring the configured excluded volume.
    fn is_reclaimable(&self, context: &ReclaimContext<'_>, volume: &ScwVolume) -> bool {
        if self.is_excluded(&volume.id) {
            return false;
        }
        // Every root is protected until no surviving server lists it as
        // attached. That includes a root recorded after its delete command:
        // the command can succeed while the server and its root remain.
        if !context.attachments_known || context.attached.contains(volume.id.as_str()) {
            return false;
        }
        if context.roots.contains_key(volume.id.as_str()) {
            return true;
        }
        is_expired_orphan(volume, context.now_unix_seconds)
    }

    /// Reads the volumes attached to the servers that survived the sweep.
    ///
    /// An unreadable inventory makes every volume uncertain, so the caller
    /// protects all volumes and reports the failure rather than claiming a
    /// clean sweep.
    pub(super) fn attached_volumes(
        &self,
        servers: &[ScwServer],
    ) -> (BTreeSet<String>, Vec<SweepFailure>) {
        let mut attached = BTreeSet::new();
        let mut failures = Vec::new();
        for server in servers {
            match self.server_volumes(server) {
                Ok(volumes) => {
                    attached.extend(volumes.root);
                    attached.extend(volumes.non_root);
                }
                Err(err) => failures.push(SweepFailure {
                    resource: Some(server_label(server)),
                    message: format!(
                        "{}: could not read attached volumes: {err}",
                        server_label(server)
                    ),
                }),
            }
        }
        (attached, failures)
    }

    /// Reports whether `volume_id` is the configured excluded volume.
    fn is_excluded(&self, volume_id: &str) -> bool {
        self.config.excluded_volume_id.as_deref() == Some(volume_id)
    }

    /// Counts expired orphan volumes without deleting or reporting them.
    pub(super) fn count_expired_orphans(
        &self,
        now_unix_seconds: u64,
        attached: &BTreeSet<String>,
    ) -> Result<usize, JanitorError> {
        let local = self.list_instance_volumes()?;
        let block = self.list_volumes()?;
        Ok(local
            .iter()
            .chain(block.iter())
            .filter(|volume| {
                !self.is_excluded(&volume.id)
                    && !attached.contains(volume.id.as_str())
                    && is_expired_orphan(volume, now_unix_seconds)
            })
            .count())
    }
}

/// Reports whether a volume carries the expired ephemeral ownership tags.
fn is_expired_orphan(volume: &ScwVolume, now_unix_seconds: u64) -> bool {
    has_tag(&volume.tags, "mriya")
        && has_tag(&volume.tags, "ephemeral")
        && expiry_second(&volume.tags).is_some_and(|expires| expires <= now_unix_seconds)
}

/// Returns the run that owned `volume`, falling back to its own tag.
fn owning_run(root_volumes: &BTreeMap<String, Option<String>>, volume: &ScwVolume) -> String {
    root_volumes
        .get(volume.id.as_str())
        .and_then(Clone::clone)
        .or_else(|| run_tag(&volume.tags))
        .unwrap_or_else(|| String::from("unknown"))
}
