//! Ownership-aware cleanup for the Scaleway backend.
//!
//! Cleanup is driven entirely by the ledger. For each owned server it powers
//! the guest off, detaches every volume the ledger does not own as a transient
//! resource, deletes the server, and verifies it is gone. Owned volumes and
//! public IPs are then deleted through the API that owns each one and verified
//! absent. Retained and borrowed volumes are re-checked at the end: they must
//! still exist and must no longer be attached.
//!
//! Every step's result is collected, so one failure does not hide another; a
//! confirmed absence is success, and an authentication or authorization
//! failure is a failure, never a silent pass.

mod protection;
mod reconcile;

use crate::{
    backend::InstanceHandle,
    cleanup::{CleanupFailure, CleanupReport},
    ownership::{ResourceKind, ResourceLedger, ResourceRef},
    scaleway::{
        ScalewayBackend,
        ScalewayBackendError,
        cleanup_support::{CleanupAccumulator, DetachOutcome, DetachSet, VolumeState, owned_ids},
        cleanup_volumes::AmbientProtection,
        lifecycle::{
            models::{Presence, ServerModel},
            records::volume_ref,
        },
    },
};

/// How one pass of a present server's teardown ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TeardownAttempt {
    /// The pass ran to completion or reported its own failure.
    Finished,
    /// A teardown read or detach answered not found; a 404 is evidence, not
    /// proof, so absence must be confirmed before acting on it.
    Vanished,
}

impl ScalewayBackend {
    /// Removes every owned resource and verifies the resulting state.
    ///
    /// See [`crate::backend::Backend::cleanup`] for the contract.
    ///
    /// # Errors
    ///
    /// Returns [`CleanupFailure`] naming the residual resources and the causes
    /// that prevented verification.
    pub(crate) async fn cleanup_ledger(
        &self,
        ledger: &ResourceLedger,
    ) -> Result<CleanupReport, CleanupFailure> {
        self.cleanup_ledger_with(ledger, &AmbientProtection).await
    }

    /// Cleans one owned server, if the provider still has it.
    async fn clean_owned_server(
        &self,
        server_ref: &ResourceRef,
        ledger: &ResourceLedger,
        acc: &mut CleanupAccumulator,
    ) {
        // A recovered server that could not be written to the journal must
        // keep its resources: deleting them would destroy an allocation whose
        // identifiers a later recovery could no longer find.
        if acc.is_blocked(server_ref) {
            return;
        }
        // Every operation below is scoped to the ledger's zone, so a record
        // from another zone would be read and deleted through the wrong one.
        if server_ref.zone() != ledger.scope().zone {
            acc.add(
                server_ref.clone(),
                format!(
                    "recorded in zone {zone}, but the ledger is scoped to {scope}",
                    zone = server_ref.zone(),
                    scope = ledger.scope().zone
                ),
            );
            return;
        }
        match self.server_presence(server_ref, &acc.project_id).await {
            Ok(Presence::ConfirmedAbsent) => acc.removed(server_ref.clone()),
            Ok(Presence::Present(server)) => {
                if let Err(error) = self.classify_unrecorded(&server, ledger).await {
                    // Deleting the server before its unrecorded root and IPs
                    // are durable would lose the only way to rediscover them.
                    // The server is named as the residual because its own
                    // delete is what must not proceed; an unresolved root
                    // records no volume, so the screen text keeps it visible.
                    let cause = format!(
                        "unrecorded resources could not be recorded before deletion: {error}"
                    );
                    acc.add(server_ref.clone(), cause);
                    return;
                }
                self.clean_present_server(&server, ledger, acc).await;
            }
            Err(error) => acc.add(server_ref.clone(), error.to_string()),
        }
    }

    /// Powers off, detaches preserved volumes, and deletes a present server.
    ///
    /// A teardown read or detach that answers not found does not prove the
    /// server is gone, so absence is confirmed through an identity-checked
    /// presence read before anything else. When that read still finds the
    /// server, one restart runs the teardown from the verified attachment map
    /// the read reports; a second not-found answer is reported as residue
    /// rather than retried forever.
    async fn clean_present_server(
        &self,
        server: &ServerModel,
        ledger: &ResourceLedger,
        acc: &mut CleanupAccumulator,
    ) {
        let zone = ledger.scope().zone;
        let mut current = server.clone();
        let mut has_restarted = false;
        loop {
            if self.teardown_present_server(&current, ledger, acc).await
                == TeardownAttempt::Finished
            {
                return;
            }
            let server_ref = ResourceRef::server(&current.id, &zone);
            match self.server_presence(&server_ref, &acc.project_id).await {
                Ok(Presence::ConfirmedAbsent) => {
                    acc.removed(server_ref);
                    return;
                }
                Ok(Presence::Present(refreshed)) if !has_restarted => {
                    has_restarted = true;
                    current = refreshed;
                }
                Ok(Presence::Present(_)) => {
                    acc.add(
                        server_ref,
                        "server remained present after a not-found teardown read",
                    );
                    return;
                }
                Err(error) => {
                    acc.add(server_ref, error.to_string());
                    return;
                }
            }
        }
    }

    /// Runs one teardown pass for a server the provider reported present.
    async fn teardown_present_server(
        &self,
        server: &ServerModel,
        ledger: &ResourceLedger,
        acc: &mut CleanupAccumulator,
    ) -> TeardownAttempt {
        let zone = ledger.scope().zone;
        let server_ref = ResourceRef::server(&server.id, &zone);
        let handle = InstanceHandle {
            id: server.id.clone(),
            zone: zone.clone(),
            boot_volume: None,
        };

        if let Err(error) = self
            .power_off_if_needed(&zone, &server.snapshot(), &acc.project_id)
            .await
        {
            acc.add(server_ref, format!("power off failed: {error}"));
            return TeardownAttempt::Finished;
        }

        // The detach set is derived from a fresh teardown read taken after
        // power-off: a volume attached between the first read and now would
        // otherwise be missing from the set and still attached when the server
        // is deleted. The read fails when the provider does not report the
        // attachment map, because an absent map is not evidence of detachment.
        let (refreshed, attachments) = match self
            .get_server_for_teardown(&server_ref, &acc.project_id)
            .await
        {
            Ok(pair) => pair,
            Err(ScalewayBackendError::NotFound { .. }) => return TeardownAttempt::Vanished,
            Err(error) => {
                acc.add(server_ref, format!("refresh before delete failed: {error}"));
                return TeardownAttempt::Finished;
            }
        };
        // The presence read that entered teardown may have omitted the
        // attachment map, so a boot volume first seen here would otherwise be
        // detached as preserved and then left unrecorded: no later ledger pass
        // could find it. Classifying the refreshed server records it before
        // the detach set is built; a failed classification stops the pass with
        // the server left in place for a later run.
        if let Err(error) = self.classify_unrecorded(&refreshed, ledger).await {
            let cause =
                format!("unrecorded resources could not be recorded before detach: {error}");
            acc.add(server_ref, cause);
            return TeardownAttempt::Finished;
        }
        let detach = DetachSet::for_volumes(&attachments, ledger, &zone);
        match self.detach_preserved(&handle, &detach, acc).await {
            // The detachment was verified, so the delete may proceed.
            DetachOutcome::Detached => {
                self.delete_and_verify_server(&server_ref, acc).await;
                TeardownAttempt::Finished
            }
            DetachOutcome::ServerGone => TeardownAttempt::Vanished,
            DetachOutcome::Failed => {
                acc.add(
                    server_ref,
                    "not deleted while a preserved volume may remain attached",
                );
                TeardownAttempt::Finished
            }
        }
    }

    /// Detaches every unconfirmed volume and reports any failure.
    async fn detach_preserved(
        &self,
        handle: &InstanceHandle,
        detach: &DetachSet<'_>,
        acc: &mut CleanupAccumulator,
    ) -> DetachOutcome {
        match self.detach_volumes(handle, detach.ledger).await {
            Ok(()) => DetachOutcome::Detached,
            // The server vanished between the refresh and the patch, so no
            // preserved volume remains attached to it; the caller verifies the
            // absence and records it as removed.
            Err(ScalewayBackendError::NotFound { .. }) => DetachOutcome::ServerGone,
            Err(error) => {
                let mut reported = false;
                for volume in detach.attached_volumes() {
                    acc.add(
                        volume_ref(volume, detach.zone),
                        format!("detach failed: {error}"),
                    );
                    reported = true;
                }
                // A volume attached after the refresh is not in this set, so
                // the server is named instead: the error still names the
                // lingering volume, and the server must not be deleted.
                if !reported {
                    acc.add(
                        ResourceRef::server(&handle.id, &handle.zone),
                        format!("detach failed: {error}"),
                    );
                }
                DetachOutcome::Failed
            }
        }
    }

    /// Deletes the server and confirms its absence.
    async fn delete_and_verify_server(
        &self,
        server_ref: &ResourceRef,
        acc: &mut CleanupAccumulator,
    ) {
        match self.delete_server(server_ref).await {
            Ok(()) | Err(ScalewayBackendError::NotFound { .. }) => {}
            Err(error) => {
                acc.add(server_ref.clone(), format!("delete failed: {error}"));
                return;
            }
        }

        match self.server_presence(server_ref, &acc.project_id).await {
            Ok(Presence::ConfirmedAbsent) => acc.removed(server_ref.clone()),
            Ok(Presence::Present(_)) => {
                acc.add(server_ref.clone(), "server is still present after deletion");
            }
            Err(error) => acc.add(server_ref.clone(), error.to_string()),
        }
    }

    /// Releases every owned public IP and verifies its absence.
    async fn clean_owned_ips(&self, ledger: &ResourceLedger, acc: &mut CleanupAccumulator) {
        for resource in owned_ids(ledger, ResourceKind::PublicIp) {
            self.clean_owned_ip(&resource, acc).await;
        }
    }

    /// Releases one owned public IP and verifies its absence.
    async fn clean_owned_ip(&self, resource: &ResourceRef, acc: &mut CleanupAccumulator) {
        match self.ip_presence(resource, &acc.project_id).await {
            Ok(Presence::ConfirmedAbsent) => acc.removed(resource.clone()),
            Ok(Presence::Present(_)) => {
                self.release_present_ip(resource, acc).await;
            }
            Err(error) => acc.add(resource.clone(), error.to_string()),
        }
    }

    /// Releases an IP the provider still reports, then re-checks its absence.
    async fn release_present_ip(&self, resource: &ResourceRef, acc: &mut CleanupAccumulator) {
        if let Err(error) = self.delete_ip(resource.zone(), resource.id()).await
            && !matches!(error, ScalewayBackendError::NotFound { .. })
        {
            acc.add(resource.clone(), format!("release failed: {error}"));
            return;
        }
        match self.ip_presence(resource, &acc.project_id).await {
            Ok(Presence::ConfirmedAbsent) => acc.removed(resource.clone()),
            Ok(Presence::Present(_)) => {
                acc.add(resource.clone(), "ip is still present after release");
            }
            Err(error) => acc.add(resource.clone(), error.to_string()),
        }
    }

    /// Confirms every retained and borrowed volume survived, detached.
    async fn verify_preserved(&self, ledger: &ResourceLedger, acc: &mut CleanupAccumulator) {
        let preserved = ledger
            .entries()
            .into_iter()
            .filter(|entry| !entry.disposition.is_deletable())
            .filter(|entry| {
                matches!(
                    entry.resource.kind(),
                    ResourceKind::InstanceVolume | ResourceKind::BlockVolume
                )
            })
            .map(|entry| entry.resource)
            .collect::<Vec<_>>();

        for resource in preserved {
            match self.volume_state(&resource, &acc.project_id).await {
                Ok(VolumeState::Detached) => acc.preserved(resource),
                Ok(VolumeState::AttachedTo(server)) => acc.add(
                    resource,
                    format!("preserved volume is still attached to server {server}"),
                ),
                Ok(VolumeState::Absent) => {
                    acc.add(resource, "preserved volume is missing");
                }
                Err(error) => acc.add(resource, error.to_string()),
            }
        }
    }

    /// Resolves the state of a recorded volume through its owning API.
    pub(super) async fn volume_state(
        &self,
        resource: &ResourceRef,
        project_id: &str,
    ) -> Result<VolumeState, ScalewayBackendError> {
        if resource.kind() == ResourceKind::BlockVolume {
            return self.block_volume_state(resource, project_id).await;
        }
        self.instance_volume_state(resource, project_id).await
    }

    /// Resolves a Block Storage volume's state through the Block API.
    async fn block_volume_state(
        &self,
        resource: &ResourceRef,
        project_id: &str,
    ) -> Result<VolumeState, ScalewayBackendError> {
        let state = match self.block_volume_presence(resource, project_id).await? {
            Presence::ConfirmedAbsent => VolumeState::Absent,
            Presence::Present(volume) if volume.is_in_use() => {
                VolumeState::AttachedTo(String::from("an instance"))
            }
            Presence::Present(_) => VolumeState::Detached,
        };
        Ok(state)
    }

    /// Resolves an Instances API volume's state through the Instances API.
    async fn instance_volume_state(
        &self,
        resource: &ResourceRef,
        project_id: &str,
    ) -> Result<VolumeState, ScalewayBackendError> {
        let state = match self.instance_volume_presence(resource, project_id).await? {
            Presence::ConfirmedAbsent => VolumeState::Absent,
            Presence::Present(volume) => {
                match volume.server.filter(|server| !server.id.trim().is_empty()) {
                    Some(server) => VolumeState::AttachedTo(server.id),
                    None => VolumeState::Detached,
                }
            }
        };
        Ok(state)
    }
}
