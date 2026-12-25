//! The expiry-tag sweep.
//!
//! A run tags its instance with `mriya`, `ephemeral` and
//! `mriya-expires-<unix-seconds>`. The local process normally removes the
//! instance long before that instant, but a crash, a killed shell, or a lost
//! network can leave it billing. This sweep is the independent backstop: it
//! finds instances whose expiry has passed, detaches the retained cache
//! volumes, deletes the server, and then re-lists both servers and root volumes
//! so a residual resource fails the command.
//!
//! The sweep is split by responsibility: discovery and inventory live here,
//! per-server removal in [`removal`], root and orphan reclamation in
//! [`reclaim`], and summary reporting in [`summary`].

use std::collections::BTreeMap;

mod reclaim;
mod removal;
mod summary;

use reclaim::ReclaimContext;
use summary::{SweepCounts, SweepFailure, SweepRemainder};

use super::{
    EXPIRY_TAG_PREFIX,
    Janitor,
    JanitorError,
    RUN_TAG_PREFIX,
    ScwServer,
    ScwVolume,
    SweepSummary,
    has_tag,
};
use crate::sync::CommandRunner;

/// A server's `id@zone`, used in messages and error identifiers.
pub(super) fn server_label(server: &ScwServer) -> String {
    format!("{}@{}", server.id, server.zone)
}

/// Returns the run tag a server carries, when it names one.
pub(super) fn run_tag(tags: &[String]) -> Option<String> {
    tags.iter()
        .find_map(|tag| tag.strip_prefix(RUN_TAG_PREFIX))
        .map(str::to_owned)
}

/// A volume's `id@zone`, used in error identifiers.
pub(super) fn volume_label(volume: &ScwVolume) -> String {
    format!("{}@{}", volume.id, volume.zone)
}

/// Returns the expiry second a server's tags declare.
pub(super) fn expiry_second(tags: &[String]) -> Option<u64> {
    tags.iter().find_map(|tag| {
        let value = tag.strip_prefix(EXPIRY_TAG_PREFIX)?;
        value.parse::<u64>().ok()
    })
}

/// Reports whether a server is an expired Mriya instance.
fn is_expired_server(server: &ScwServer, now_unix_seconds: u64) -> bool {
    has_tag(&server.tags, "mriya")
        && has_tag(&server.tags, "ephemeral")
        && expiry_second(&server.tags).is_some_and(|expires| expires <= now_unix_seconds)
}

impl<R: CommandRunner> Janitor<R> {
    /// Sweeps instances whose expiry tag has passed.
    ///
    /// Per-server failures do not stop the sweep: every matched server is
    /// attempted, and the final re-list decides whether anything remains.
    /// Reported caches are detached before the server is deleted, so their data
    /// survives.
    pub(super) fn sweep_expired(&self) -> Result<SweepSummary, JanitorError> {
        let now = self
            .clock
            .now_unix_seconds()
            .map_err(|err| JanitorError::Clock {
                message: err.to_string(),
            })?;
        let servers = self.list_servers()?;
        let matched = expired_servers(&servers, now);

        if self.config.dry_run {
            return self.dry_run_summary(&servers, matched.len(), now);
        }

        let removal = self.remove_expired_servers(&matched, now);
        let (remaining_servers, remaining_roots, matched_volumes, deleted_volumes) =
            self.reclaim_remainder(now, &removal.root_volumes)?;

        Self::finish_sweep(
            &SweepCounts {
                matched_servers: matched.len(),
                deleted_servers: removal.deleted_servers,
                skipped_servers: removal.skipped_servers,
                matched_volumes,
                deleted_volumes,
            },
            SweepRemainder {
                servers: remaining_servers,
                roots: remaining_roots,
                failures: removal.failures,
            },
        )
    }

    /// Re-lists survivors and reclaims any residual roots or orphan volumes.
    ///
    /// Returns the remaining expired server labels, the remaining volume
    /// entries, the matched volume count, and the deleted volume count.
    fn reclaim_remainder(
        &self,
        now_unix_seconds: u64,
        root_volumes: &BTreeMap<String, Option<String>>,
    ) -> Result<(Vec<String>, Vec<SweepFailure>, usize, usize), JanitorError> {
        let after = self.list_servers()?;
        let remaining_servers = expired_labels(&after, now_unix_seconds);
        // A tagged root can belong to any surviving Mriya server, not only an
        // expired one: read every survivor's attachments so an unrelated
        // orphan can still be reclaimed while an attached root is protected.
        let (attached, inventory_failures) = self.attached_volumes(&after);
        let context = ReclaimContext {
            roots: root_volumes,
            attached: &attached,
            attachments_known: inventory_failures.is_empty(),
            now_unix_seconds,
        };
        let (remaining_roots, matched_volumes, deleted_volumes) =
            self.reclaim_and_report(&context, &inventory_failures)?;
        Ok((
            remaining_servers,
            remaining_roots,
            matched_volumes,
            deleted_volumes,
        ))
    }

    /// Reports what a real sweep would delete, without deleting anything.
    fn dry_run_summary(
        &self,
        servers: &[ScwServer],
        matched_servers: usize,
        now_unix_seconds: u64,
    ) -> Result<SweepSummary, JanitorError> {
        let (attached, inventory_failures) = self.attached_volumes(servers);
        if !inventory_failures.is_empty() {
            let resource_ids = inventory_failures
                .iter()
                .filter_map(|failure| failure.resource.clone())
                .collect::<Vec<_>>();
            let message = inventory_failures
                .iter()
                .map(|failure| failure.message.clone())
                .collect::<Vec<_>>()
                .join("; ");
            return Err(JanitorError::NotClean {
                resource_ids,
                message,
            });
        }
        let matched_volumes = self.count_expired_orphans(now_unix_seconds, &attached)?;
        Ok(SweepSummary {
            matched_servers,
            matched_volumes,
            dry_run: true,
            ..SweepSummary::default()
        })
    }
}

/// Returns the servers whose expiry tag has passed.
fn expired_servers(servers: &[ScwServer], now_unix_seconds: u64) -> Vec<ScwServer> {
    servers
        .iter()
        .filter(|server| is_expired_server(server, now_unix_seconds))
        .cloned()
        .collect()
}

/// Returns the labels of expired servers still listed.
fn expired_labels(servers: &[ScwServer], now_unix_seconds: u64) -> Vec<String> {
    servers
        .iter()
        .filter(|server| is_expired_server(server, now_unix_seconds))
        .map(server_label)
        .collect()
}

/// Builds the ownership tags a reclaimed root must carry.
pub(super) fn ownership_tags(run: Option<&str>, now_unix_seconds: u64) -> Vec<String> {
    let mut tags = vec![
        String::from("mriya"),
        String::from("ephemeral"),
        format!("{EXPIRY_TAG_PREFIX}{now_unix_seconds}"),
    ];
    if let Some(run_id) = run {
        tags.push(format!("{RUN_TAG_PREFIX}{run_id}"));
    }
    tags
}
