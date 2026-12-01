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
            return Ok(SweepSummary {
                matched_servers: matched.len(),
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
            match self.remove_expired_server(server, &mut root_volumes) {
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
        let remaining_roots = self.remaining_root_ids(&root_volumes)?;

        let no_resources = remaining_servers.is_empty() && remaining_roots.is_empty();
        if no_resources && failures.is_empty() {
            return Ok(SweepSummary {
                matched_servers: matched.len(),
                deleted_servers,
                deleted_volumes: 0,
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
    ) -> Result<(), JanitorError> {
        let volumes = self.server_volumes(server)?;
        if let Some(root) = &volumes.root {
            if self.config.excluded_volume_id.as_deref() == Some(root.as_str()) {
                return Err(JanitorError::DeleteFailed {
                    resource_ids: vec![server_label(server)],
                    message: format!(
                        "the root volume {root} is excluded from deletion; the server was skipped"
                    ),
                });
            }
            root_volumes.insert(root.clone(), run_tag(&server.tags));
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
        self.delete_expired_server(server)?;
        Ok(())
    }

    /// Returns the recorded root volumes still present, deleting them first.
    ///
    /// A root that survived the server delete is still owned by the run, and
    /// this sweep is the last place that attribution is available. Deleting it
    /// by the identifier observed before the server went away is what keeps a
    /// residual from becoming unattributable on a later sweep. A delete that
    /// fails is reported with the run that owned it.
    fn remaining_root_ids(
        &self,
        root_volumes: &BTreeMap<String, Option<String>>,
    ) -> Result<Vec<String>, JanitorError> {
        if root_volumes.is_empty() {
            return Ok(Vec::new());
        }
        let local = self.list_local_volumes()?;
        let block = self.list_volumes()?;
        let present = local
            .iter()
            .map(|volume| (RootKind::Local, volume))
            .chain(block.iter().map(|volume| (RootKind::Block, volume)))
            .filter(|(_, volume)| root_volumes.contains_key(volume.id.as_str()))
            .collect::<Vec<_>>();
        if present.is_empty() {
            return Ok(Vec::new());
        }

        let mut failures = Vec::new();
        for (kind, volume) in &present {
            let deleted = match kind {
                RootKind::Local => self.delete_local_volume(volume),
                RootKind::Block => self.delete_volume(volume),
            };
            if let Err(err) = deleted {
                failures.push(format!(
                    "{} (run {}): could not delete the residual root: {err}",
                    volume_label(volume),
                    owning_run(root_volumes, &volume.id)
                ));
            }
        }

        // Re-list so the result describes what is present now, not what was
        // present before the delete request.
        let after_local = self.list_local_volumes()?;
        let after_block = self.list_volumes()?;
        let mut remaining = after_local
            .iter()
            .chain(after_block.iter())
            .filter(|volume| root_volumes.contains_key(volume.id.as_str()))
            .map(|volume| match root_volumes.get(volume.id.as_str()) {
                Some(Some(run)) => format!("{} (run {run})", volume_label(volume)),
                _ => volume_label(volume),
            })
            .collect::<Vec<_>>();
        remaining.append(&mut failures);
        Ok(remaining)
    }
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
