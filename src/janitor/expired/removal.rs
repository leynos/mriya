//! Per-server removal for the expiry sweep.
//!
//! Removing one expired server is a fixed provider sequence: check the
//! excluded root, quiesce the guest, detach retained caches, tag the boot
//! volume, then delete the server with its boot volume. Keeping each step in
//! its own unit makes the cleanup order explicit and lets a failure cite the
//! step that stopped the server from being removed.

use std::collections::BTreeMap;

use super::{
    Janitor,
    JanitorError,
    ScwServer,
    ScwVolume,
    ownership_tags,
    run_tag,
    server_label,
    summary::SweepFailure,
};
use crate::{janitor::types::RootKind, sync::CommandRunner};

/// What one sweep's per-server removal phase did.
#[derive(Default)]
pub(super) struct ServerRemoval {
    /// Servers deleted successfully.
    pub(super) deleted_servers: usize,
    /// Servers skipped after a failure.
    pub(super) skipped_servers: usize,
    /// Boot volumes recorded after a successful server delete.
    pub(super) root_volumes: BTreeMap<String, Option<String>>,
    /// Per-server failures, each with the server identifier kept separate
    /// from its diagnostic.
    pub(super) failures: Vec<SweepFailure>,
}

/// The server and boot volume a tag attempt addresses.
#[derive(Clone, Copy)]
struct RootTagTarget<'a> {
    /// Server the boot volume belongs to.
    server: &'a ScwServer,
    /// Identifier of the boot volume.
    id: &'a str,
    /// API that addresses the boot volume, when its type was reported.
    kind: Option<RootKind>,
}

impl<R: CommandRunner> Janitor<R> {
    /// Removes every matched expired server, recording per-server failures.
    ///
    /// A failure on one server never stops the sweep: every matched server is
    /// attempted, and the caller re-lists afterwards to decide what remains.
    pub(super) fn remove_expired_servers(
        &self,
        matched: &[ScwServer],
        now_unix_seconds: u64,
    ) -> ServerRemoval {
        let mut report = ServerRemoval::default();
        for server in matched {
            match self.remove_expired_server(server, &mut report.root_volumes, now_unix_seconds) {
                Ok(()) => report.deleted_servers += 1,
                Err(err) => {
                    report.skipped_servers += 1;
                    report.failures.push(SweepFailure {
                        resource: Some(server_label(server)),
                        message: format!("{}: {err}", server_label(server)),
                    });
                }
            }
        }
        report
    }

    /// Removes one expired server after its root and cache volumes are safe.
    fn remove_expired_server(
        &self,
        server: &ScwServer,
        root_volumes: &mut BTreeMap<String, Option<String>>,
        now_unix_seconds: u64,
    ) -> Result<(), JanitorError> {
        let volumes = self.server_volumes(server)?;
        let root = volumes.root.clone();
        self.ensure_root_not_excluded(server, root.as_deref())?;
        self.quiesce_for_detach(server)?;
        self.detach_cache_volumes(server, &volumes.non_root)?;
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
        self.delete_expired_server(server)?;
        // Record the root only after the server delete succeeded: a server
        // skipped because it could not be stopped or its cache detached is
        // still running, and its boot volume must not be deleted underneath it.
        if let Some(root_id) = root {
            root_volumes.insert(root_id, run_tag(&server.tags));
        }
        Ok(())
    }

    /// Refuses to delete a server whose reported boot volume is excluded.
    fn ensure_root_not_excluded(
        &self,
        server: &ScwServer,
        root: Option<&str>,
    ) -> Result<(), JanitorError> {
        let Some(root_id) = root else {
            return Ok(());
        };
        if self.config.excluded_volume_id.as_deref() == Some(root_id) {
            return Err(JanitorError::DeleteFailed {
                resource_ids: vec![server_label(server)],
                message: format!(
                    "the root volume {root_id} is excluded from deletion; the server was skipped"
                ),
            });
        }
        Ok(())
    }

    /// Stops a running server before its cache volumes are detached.
    ///
    /// A partially failed earlier sweep can leave a server stopped and still
    /// tagged. The provider's stop action expects a running server, so
    /// repeating it would fail the sweep and skip the server forever.
    fn quiesce_for_detach(&self, server: &ScwServer) -> Result<(), JanitorError> {
        if server.state.as_deref() == Some("stopped") {
            return Ok(());
        }
        self.stop_expired_server(server)
            .map(|_output| ())
            .map_err(|err| JanitorError::DeleteFailed {
                resource_ids: vec![server_label(server)],
                message: format!(
                    "could not stop the server before detaching volumes: {err}; the server was skipped"
                ),
            })
    }

    /// Detaches every non-root volume so it survives the server deletion.
    fn detach_cache_volumes(
        &self,
        server: &ScwServer,
        non_root: &[String],
    ) -> Result<(), JanitorError> {
        for volume in non_root {
            self.detach_volume(server, volume)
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
        Ok(())
    }

    /// Deletes the quiesced server, removing its boot volume with it.
    fn delete_expired_server(&self, server: &ScwServer) -> Result<(), JanitorError> {
        self.server_action(
            server,
            "delete",
            &["with-ip=true", "with-volumes=all", "force-shutdown=true"],
        )
        .map(|_output| ())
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
            volume_type: kind.map(|root_kind| match root_kind {
                RootKind::Local => String::from("l_ssd"),
                RootKind::Block => String::from("sbs_volume"),
            }),
        };
        // The adapter has already mapped the provider's type name onto the
        // API that addresses it; an unknown type is Block Storage, the
        // provider's newer default.
        let tagged = match kind {
            Some(RootKind::Local) => self.tag_local_volume(&volume, tags),
            _ => self.tag_block_volume(&volume, tags),
        };
        tagged
            .map(|_output| ())
            .map_err(|err| JanitorError::DeleteFailed {
                resource_ids: vec![server_label(server)],
                message: format!(
                    "could not tag root volume {root_id} before deletion: {err}; the server was skipped"
                ),
            })
    }
}
