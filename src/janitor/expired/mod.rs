//! The expiry-tag sweep.
//!
//! A run tags its instance with `mriya`, `ephemeral` and
//! `mriya-expires-<unix-seconds>`. The local process normally removes the
//! instance long before that instant, but a crash, a killed shell, or a lost
//! network can leave it billing. This sweep is the independent backstop: it
//! finds instances whose expiry has passed, detaches the retained cache
//! volumes, deletes the server, and then re-lists both servers and root volumes
//! so a residual resource fails the command.

use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

mod reclaim;

use reclaim::ReclaimContext;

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
        let now = match self.config.now_unix_seconds {
            Some(now) => now,
            None => current_unix_seconds()?,
        };
        let servers = self.list_servers()?;
        let matched = servers
            .iter()
            .filter(|server| is_expired_server(server, now))
            .cloned()
            .collect::<Vec<_>>();

        if self.config.dry_run {
            return self.dry_run_summary(&servers, matched.len(), now);
        }

        let mut deleted_servers = 0;
        let mut skipped_servers = 0;
        // Root identifiers are kept with the run tag that owns them: the
        // sweep reports its own residuals, and a later sweep that cannot see
        // the server can still name the run that owned the volume.
        let mut root_volumes = BTreeMap::new();
        let mut failures = Vec::new();
        for server in &matched {
            match self.remove_expired_server(server, &mut root_volumes, now) {
                Ok(()) => deleted_servers += 1,
                Err(err) => {
                    skipped_servers += 1;
                    failures.push(format!("{}: {err}", server_label(server)));
                }
            }
        }

        let after = self.list_servers()?;
        let remaining_servers = after
            .iter()
            .filter(|server| is_expired_server(server, now))
            .map(server_label)
            .collect::<Vec<_>>();
        // A tagged root can belong to any surviving Mriya server, not only an
        // expired one: read every survivor's attachments so an unrelated
        // orphan can still be reclaimed while an attached root is protected.
        let (attached, inventory_failures) = self.attached_volumes(&after);
        let context = ReclaimContext {
            roots: &root_volumes,
            attached: &attached,
            attachments_known: inventory_failures.is_empty(),
            now_unix_seconds: now,
        };
        let (remaining_roots, matched_volumes, deleted_volumes) =
            self.reclaim_and_report(&context, &inventory_failures)?;

        Self::finish_sweep(
            SweepCounts {
                matched_servers: matched.len(),
                deleted_servers,
                skipped_servers,
                matched_volumes,
                deleted_volumes,
            },
            SweepRemainder {
                servers: remaining_servers,
                roots: remaining_roots,
                failures,
            },
        )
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
            return Err(JanitorError::NotClean {
                resource_ids: Vec::new(),
                message: inventory_failures.join("; "),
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

    /// Records a clean sweep, or reports every resource that remains.
    fn finish_sweep(
        counts: SweepCounts,
        remainder: SweepRemainder,
    ) -> Result<SweepSummary, JanitorError> {
        let no_resources = remainder.servers.is_empty() && remainder.roots.is_empty();
        if no_resources && remainder.failures.is_empty() {
            return Ok(SweepSummary {
                matched_servers: counts.matched_servers,
                deleted_servers: counts.deleted_servers,
                deleted_volumes: counts.deleted_volumes,
                matched_volumes: counts.matched_volumes,
                skipped_servers: counts.skipped_servers,
                dry_run: false,
            });
        }

        let failures = if remainder.failures.is_empty() {
            String::from("none")
        } else {
            remainder.failures.join("; ")
        };
        let message = format!(
            concat!(
                "servers remaining: {:?}; root volumes remaining: {:?}; ",
                "per-server failures: {failures}"
            ),
            remainder.servers,
            remainder.roots,
            failures = failures
        );
        let mut resource_ids = remainder.servers;
        resource_ids.extend(remainder.roots);
        resource_ids.extend(remainder.failures);
        Err(JanitorError::NotClean {
            resource_ids,
            message,
        })
    }

    /// Detaches the cache volumes then deletes one expired server.
    fn remove_expired_server(
        &self,
        server: &ScwServer,
        root_volumes: &mut BTreeMap<String, Option<String>>,
        now_unix_seconds: u64,
    ) -> Result<(), JanitorError> {
        let volumes = self.server_volumes(server)?;
        let root = volumes.root.clone();
        if let Some(root_id) = &root
            && self.config.excluded_volume_id.as_deref() == Some(root_id.as_str())
        {
            return Err(JanitorError::DeleteFailed {
                resource_ids: vec![server_label(server)],
                message: format!(
                    "the root volume {root_id} is excluded from deletion; the server was skipped"
                ),
            });
        }
        // A partially failed earlier sweep can leave a server stopped and
        // still tagged. The provider's stop action expects a running server,
        // so repeating it would fail the sweep and skip the server forever.
        if server.state.as_deref() != Some("stopped") {
            self.stop_expired_server(server)
                .map_err(|err| JanitorError::DeleteFailed {
                    resource_ids: vec![server_label(server)],
                    message: format!(
                        concat!(
                            "could not stop the server before detaching volumes: {err}; ",
                            "the server was skipped"
                        ),
                        err = err
                    ),
                })?;
        }
        for volume in volumes.non_root {
            self.detach_volume(server, &volume)
                .map_err(|err| JanitorError::DeleteFailed {
                    resource_ids: vec![server_label(server)],
                    message: format!(
                        concat!(
                            "could not detach volume {volume}: {err}; the server was skipped ",
                            "so the volume is not deleted with it"
                        ),
                        volume = volume,
                        err = err
                    ),
                })?;
        }
        // Tag the root before the server can disappear. If this fails, the
        // server is skipped: an untagged root whose server is gone can never be
        // attributed again.
        if let Some(root_id) = &root {
            let tags = ownership_tags(run_tag(&server.tags).as_deref(), now_unix_seconds);
            self.tag_root_for_server(
                RootTagTarget {
                    server,
                    id: root_id,
                    kind: volumes.root_type,
                },
                &tags,
            )?;
        }
        self.server_action(
            server,
            "delete",
            &["with-ip=true", "with-volumes=all", "force-shutdown=true"],
        )?;
        // Record the root only after the server delete succeeded: a server
        // skipped because it could not be stopped or its cache detached is
        // still running, and its boot volume must not be deleted underneath it.
        if let Some(root_id) = root {
            root_volumes.insert(root_id, run_tag(&server.tags));
        }
        Ok(())
    }

    /// Tags the boot volume of `server` with its ownership tags.
    fn tag_root_for_server(
        &self,
        target: RootTagTarget<'_>,
        tags: &[String],
    ) -> Result<(), JanitorError> {
        let RootTagTarget {
            server,
            id: root_id,
            kind,
        } = target;
        let volume = ScwVolume {
            id: root_id.to_owned(),
            zone: server.zone.clone(),
            tags: Vec::new(),
        };
        // The adapter has already mapped the provider's type name onto the
        // API that addresses it; an unknown type is Block Storage, the
        // provider's newer default.
        let tagged = match kind {
            Some(super::types::RootKind::Local) => self.tag_local_volume(&volume, tags),
            _ => self.tag_block_volume(&volume, tags),
        };
        tagged.map(|_output| ()).map_err(|err| JanitorError::DeleteFailed {
            resource_ids: vec![server_label(server)],
            message: format!(
                "could not tag root volume {root_id} before deletion: {err}; the server was skipped"
            ),
        })
    }
}

/// Counts one sweep reports, before deciding whether it is clean.
#[derive(Clone, Copy)]
struct SweepCounts {
    /// Servers the sweep matched.
    matched_servers: usize,
    /// Servers deleted.
    deleted_servers: usize,
    /// Servers skipped after a failure.
    skipped_servers: usize,
    /// Volumes the reclamation policy selected.
    matched_volumes: usize,
    /// Volumes actually deleted.
    deleted_volumes: usize,
}

/// Resources a sweep could not clear.
struct SweepRemainder {
    /// Expired servers still listed.
    servers: Vec<String>,
    /// Root or orphan volumes still listed.
    roots: Vec<String>,
    /// Per-server failures.
    failures: Vec<String>,
}

/// The server and boot volume a tag attempt addresses.
#[derive(Clone, Copy)]
struct RootTagTarget<'a> {
    /// Server the boot volume belongs to.
    server: &'a ScwServer,
    /// Identifier of the boot volume.
    id: &'a str,
    /// API that addresses the boot volume, when its type was reported.
    kind: Option<super::types::RootKind>,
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

/// Returns the current Unix time in seconds.
///
/// # Errors
///
/// Returns [`JanitorError::Clock`] when the system clock predates the Unix
/// epoch. A sweep must not guess its time: an earlier timestamp would leave
/// expired resources behind.
fn current_unix_seconds() -> Result<u64, JanitorError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(|err| JanitorError::Clock {
            message: err.to_string(),
        })
}
