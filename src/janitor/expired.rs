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
fn server_label(server: &ScwServer) -> String { format!("{}@{}", server.id, server.zone) }

/// Returns the run tag a server carries, when it names one.
fn run_tag(tags: &[String]) -> Option<String> {
    tags.iter()
        .find_map(|tag| tag.strip_prefix(RUN_TAG_PREFIX))
        .map(str::to_owned)
}

/// A volume's `id@zone`, used in error identifiers.
fn volume_label(volume: &ScwVolume) -> String { format!("{}@{}", volume.id, volume.zone) }

/// Returns the expiry second a server's tags declare.
fn expiry_second(tags: &[String]) -> Option<u64> {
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
            .config
            .now_unix_seconds
            .unwrap_or_else(current_unix_seconds);
        let matched = self
            .list_servers()?
            .into_iter()
            .filter(|server| is_expired_server(server, now))
            .collect::<Vec<_>>();

        if self.config.dry_run {
            let matched_volumes = self.count_expired_orphans(now)?;
            return Ok(SweepSummary {
                matched_servers: matched.len(),
                matched_volumes,
                dry_run: true,
                ..SweepSummary::default()
            });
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

        let remaining_servers = self
            .list_servers()?
            .into_iter()
            .filter(|server| is_expired_server(server, now))
            .map(|server| server_label(&server))
            .collect::<Vec<_>>();
        // A tagged root can belong to a server whose deletion failed or was
        // interrupted. Until no expired server remains, reclaiming volumes
        // could delete a boot disk under a live guest, so wait for a later
        // sweep in that case.
        let (remaining_roots, matched_volumes, deleted_volumes) = if remaining_servers.is_empty() {
            self.reclaim_and_report(&root_volumes, now)?
        } else {
            (Vec::new(), 0, 0)
        };

        let no_resources = remaining_servers.is_empty() && remaining_roots.is_empty();
        if no_resources && failures.is_empty() {
            return Ok(SweepSummary {
                matched_servers: matched.len(),
                deleted_servers,
                deleted_volumes,
                matched_volumes,
                skipped_servers,
                dry_run: false,
            });
        }

        let message = format!(
            "servers remaining: {remaining_servers:?}; root volumes remaining: \
             {remaining_roots:?}; per-server failures: {}",
            if failures.is_empty() {
                String::from("none")
            } else {
                failures.join("; ")
            }
        );
        let mut resource_ids = remaining_servers;
        resource_ids.extend(remaining_roots);
        resource_ids.extend(failures.iter().cloned());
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
        self.stop_expired_server(server).map_err(|err| {
            JanitorError::DeleteFailed {
                resource_ids: vec![server_label(server)],
                message: format!(
                    "could not stop the server before detaching volumes: {err}; the server was                      skipped"
                ),
            }
        })?;
        for volume in volumes.non_root {
            self.detach_volume(server, &volume)
                .map_err(|err| JanitorError::DeleteFailed {
                    resource_ids: vec![server_label(server)],
                    message: format!(
                        "could not detach volume {volume}: {err}; the server was skipped so the \
                         volume is not deleted with it"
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
                    volume_type: volumes.root_type.as_deref(),
                },
                &tags,
            )?;
        }
        self.delete_expired_server(server)?;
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
            volume_type,
        } = target;
        let volume = ScwVolume {
            id: root_id.to_owned(),
            zone: server.zone.clone(),
            tags: Vec::new(),
        };
        // `sbs_volume` is Block Storage; every other known type is the
        // instance-volume API. An unknown type is treated as Block Storage,
        // which is the provider's newer default.
        let tagged = match volume_type {
            Some("l_ssd" | "scratch") => self.tag_local_volume(&volume, tags),
            _ => self.tag_block_volume(&volume, tags),
        };
        tagged.map(|_output| ()).map_err(|err| JanitorError::DeleteFailed {
            resource_ids: vec![server_label(server)],
            message: format!(
                "could not tag root volume {root_id} before deletion: {err}; the server was skipped"
            ),
        })
    }

    /// Deletes recorded roots and previously tagged orphan roots, then reports
    /// whatever is still present.
    ///
    /// A root that survives the server delete was tagged before the server was
    /// deleted, so a later sweep that lists volumes can still find it. The
    /// same listing also reclaims volumes that an earlier sweep tagged but
    /// could not delete. The configured excluded volume is never selected.
    fn reclaim_and_report(
        &self,
        root_volumes: &BTreeMap<String, Option<String>>,
        now_unix_seconds: u64,
    ) -> Result<(Vec<String>, usize, usize), JanitorError> {
        let local = self.list_local_volumes()?;
        let block = self.list_volumes()?;
        let targets = local
            .iter()
            .map(|volume| (RootKind::Local, volume))
            .chain(block.iter().map(|volume| (RootKind::Block, volume)))
            .filter(|(_, volume)| self.is_reclaimable(root_volumes, volume, now_unix_seconds))
            .collect::<Vec<_>>();
        if targets.is_empty() {
            return Ok((Vec::new(), 0, 0));
        }

        let mut failures = Vec::new();
        let mut deleted_volumes = 0;
        for (kind, volume) in &targets {
            let deleted = match kind {
                RootKind::Local => self.delete_local_volume(volume),
                RootKind::Block => self.delete_volume(volume),
            };
            match deleted {
                Ok(_) => deleted_volumes += 1,
                Err(err) => failures.push(format!(
                    "{} (run {}): could not delete the residual root: {err}",
                    volume_label(volume),
                    owning_run(root_volumes, &volume.id)
                )),
            }
        }

        // Re-list so the result describes what is present now, not what was
        // present before the delete requests.
        let after_local = self.list_local_volumes()?;
        let after_block = self.list_volumes()?;
        let mut remaining = after_local
            .iter()
            .chain(after_block.iter())
            .filter(|volume| self.is_reclaimable(root_volumes, volume, now_unix_seconds))
            .map(|volume| match root_volumes.get(volume.id.as_str()) {
                Some(Some(run)) => format!("{} (run {run})", volume_label(volume)),
                _ => format!("{} (tagged orphan)", volume_label(volume)),
            })
            .collect::<Vec<_>>();
        remaining.append(&mut failures);
        Ok((remaining, targets.len(), deleted_volumes))
    }

    /// Reports whether one listed volume belongs to this sweep and may be
    /// deleted, honouring the configured excluded volume.
    fn is_reclaimable(
        &self,
        root_volumes: &BTreeMap<String, Option<String>>,
        volume: &ScwVolume,
        now_unix_seconds: u64,
    ) -> bool {
        !self.is_excluded(&volume.id)
            && (root_volumes.contains_key(volume.id.as_str())
                || is_expired_orphan(volume, now_unix_seconds))
    }

    /// Reports whether `volume_id` is the configured excluded volume.
    fn is_excluded(&self, volume_id: &str) -> bool {
        self.config.excluded_volume_id.as_deref() == Some(volume_id)
    }

    /// Counts expired orphan volumes without deleting or reporting them.
    fn count_expired_orphans(&self, now_unix_seconds: u64) -> Result<usize, JanitorError> {
        let local = self.list_local_volumes()?;
        let block = self.list_volumes()?;
        Ok(local
            .iter()
            .chain(block.iter())
            .filter(|volume| {
                !self.is_excluded(&volume.id) && is_expired_orphan(volume, now_unix_seconds)
            })
            .count())
    }
}

/// The server and boot volume a tag attempt addresses.
#[derive(Clone, Copy)]
struct RootTagTarget<'a> {
    /// Server the boot volume belongs to.
    server: &'a ScwServer,
    /// Identifier of the boot volume.
    id: &'a str,
    /// Provider volume type, when the detail reported one.
    volume_type: Option<&'a str>,
}

/// Reports whether a volume carries the expired ephemeral ownership tags.
fn is_expired_orphan(volume: &ScwVolume, now_unix_seconds: u64) -> bool {
    has_tag(&volume.tags, "mriya")
        && has_tag(&volume.tags, "ephemeral")
        && expiry_second(&volume.tags).is_some_and(|expires| expires <= now_unix_seconds)
}

/// Builds the ownership tags a reclaimed root must carry.
fn ownership_tags(run: Option<&str>, now_unix_seconds: u64) -> Vec<String> {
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

/// Which provider listing reported a root volume.
#[derive(Clone, Copy)]
enum RootKind {
    /// An instance (local) volume.
    Local,
    /// A Block Storage volume.
    Block,
}

/// Returns the run that owned `volume_id`, or `unknown` when it was unnamed.
fn owning_run(root_volumes: &BTreeMap<String, Option<String>>, volume_id: &str) -> String {
    root_volumes
        .get(volume_id)
        .and_then(Clone::clone)
        .unwrap_or_else(|| String::from("unknown"))
}

/// Returns the current Unix time in seconds.
fn current_unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}
