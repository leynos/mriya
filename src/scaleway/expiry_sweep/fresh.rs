//! Fresh provider re-reads for one expired production run.
//!
//! Before cleanup touches anything, each candidate is re-read through
//! [`SweepProvider`]. A resource that has since changed ownership, moved out
//! of scope, or disappeared is skipped; an attachment's ownership is decided
//! by its tags so a retained cache is never deleted. Pure tag and scope
//! decisions live in `fresh_support.rs`.

use std::collections::HashMap;

use super::{
    FreshResources,
    fresh_support::{
        ResourceLabel,
        attachment_disposition,
        identity_matches,
        ip_owned,
        needs_tagging,
    },
    port::{SweepError, SweepProvider},
    rules::scope_matches,
};
use crate::{
    cleanup::ResidualResource,
    ownership::{AllocationScope, Disposition, ResourceRef, StorageFamily},
    scaleway::{
        lifecycle::models::{PublicIpModel, ServerModel, VolumeModel},
        run_identity::RunIdentity,
    },
};

/// Shared context for re-reading one run's candidate resources.
pub(super) struct FreshReader<'a, P: SweepProvider> {
    /// Provider port used for re-reads and best-effort tagging.
    provider: &'a P,
    /// Allocation scope the run belongs to.
    scope: &'a AllocationScope,
    /// Expected production identity.
    identity: &'a RunIdentity,
}

impl<'a, P: SweepProvider> FreshReader<'a, P> {
    /// Creates a reader bounded to one run's scope and identity.
    pub(super) const fn new(
        provider: &'a P,
        scope: &'a AllocationScope,
        identity: &'a RunIdentity,
    ) -> Self {
        Self {
            provider,
            scope,
            identity,
        }
    }

    /// Re-reads one server and its verified attachments.
    pub(super) async fn re_read_server(&self, server_id: &str, resources: &mut FreshResources) {
        let resource = ResourceRef::server(server_id, self.scope.zone.clone());
        let (server, attachments) = match self
            .provider
            .get_server_for_teardown(&resource, &self.scope.project_id)
            .await
        {
            Ok(found) => found,
            Err(SweepError::NotFound) => return,
            Err(error) => {
                resources.failures.push(ResidualResource::new(
                    resource,
                    format!("server re-read failed: {error}"),
                ));
                return;
            }
        };
        if !identity_matches(&server.tags, self.identity) {
            return;
        }
        let mut collected = FreshResources::default();
        if let Err(cause) = self.collect_attachments(&attachments, &mut collected).await {
            resources.failures.push(ResidualResource::new(
                resource,
                format!("server retained because {cause}"),
            ));
            return;
        }
        if let Err(cause) = self.collect_attached_ips(&server, &mut collected).await {
            resources.failures.push(ResidualResource::new(
                resource,
                format!("server retained because {cause}"),
            ));
            return;
        }
        collected.servers.push(server.id);
        resources.servers.append(&mut collected.servers);
        resources.volumes.append(&mut collected.volumes);
        resources.ips.append(&mut collected.ips);
        resources.failures.append(&mut collected.failures);
        resources.warnings.append(&mut collected.warnings);
    }

    /// Collects root, owned attachments, and preserved attachments of one server.
    async fn collect_attachments(
        &self,
        attachments: &HashMap<String, VolumeModel>,
        resources: &mut FreshResources,
    ) -> Result<(), String> {
        let root = attachments.get("0").ok_or_else(|| {
            String::from("its root volume was not reported in the attachment map")
        })?;
        let root_family = self.resolve_attachment_family(root).await?;
        let root_ref = self.volume_ref(&root.id, root_family);
        if needs_tagging(
            &root_ref,
            ResourceLabel::RootVolume,
            &root.tags,
            self.identity,
        )? {
            self.tag_volume(&root_ref, resources).await;
        }
        resources.volumes.push((root_ref, Disposition::Owned));
        self.collect_other_attachments(attachments, resources).await
    }

    /// Records every non-root attachment as owned or retained.
    async fn collect_other_attachments(
        &self,
        attachments: &HashMap<String, VolumeModel>,
        resources: &mut FreshResources,
    ) -> Result<(), String> {
        for (index, volume) in attachments {
            if index == "0" {
                continue;
            }
            let family = self.resolve_attachment_family(volume).await?;
            let reference = self.volume_ref(&volume.id, family);
            let disposition = attachment_disposition(&volume.tags, self.identity);
            resources.volumes.push((reference, disposition));
        }
        Ok(())
    }

    /// Resolves an attached volume's storage family without guessing.
    async fn resolve_attachment_family(
        &self,
        volume: &VolumeModel,
    ) -> Result<StorageFamily, String> {
        if !volume.volume_type.trim().is_empty() {
            return Ok(volume.storage_family());
        }
        self.provider
            .resolve_storage_family(self.scope, &volume.id)
            .await
            .map_err(|error| {
                format!(
                    "attachment volume {} storage family could not be resolved: {error}",
                    volume.id
                )
            })
    }

    /// Verifies and records every dynamic public address attached to the server.
    async fn collect_attached_ips(
        &self,
        server: &ServerModel,
        resources: &mut FreshResources,
    ) -> Result<(), String> {
        for ip in server.ip_allocations() {
            if !ip.dynamic {
                continue;
            }
            if !ip.project.trim().is_empty() && ip.project != self.scope.project_id {
                return Err(format!(
                    "attached public IP {} reports a different project",
                    ip.id
                ));
            }
            self.re_read_attached_ip(&ip.id, resources).await?;
        }
        Ok(())
    }

    /// Re-reads one attached dynamic address and records it when owned.
    async fn re_read_attached_ip(
        &self,
        ip_id: &str,
        resources: &mut FreshResources,
    ) -> Result<(), String> {
        let resource = ResourceRef::public_ip(ip_id, &self.scope.zone, true);
        let fresh = match self.provider.get_ip(&resource).await {
            Ok(fresh) => fresh,
            Err(SweepError::NotFound) => return Ok(()),
            Err(error) => {
                return Err(format!(
                    "attached public IP {ip_id} could not be re-read: {error}"
                ));
            }
        };
        if !fresh.dynamic || !self.in_scope(&fresh.project, &fresh.zone) {
            return Err(format!(
                "attached public IP {ip_id} no longer matches the server scope"
            ));
        }
        let ip_ref = ResourceRef::public_ip(&fresh.id, &self.scope.zone, true);
        if needs_tagging(
            &ip_ref,
            ResourceLabel::AttachedPublicIp,
            &fresh.tags,
            self.identity,
        )? {
            self.tag_attached_ip(&ip_ref, resources).await;
        }
        resources.ips.push((
            ResourceRef::public_ip(&fresh.id, &self.scope.zone, true),
            Disposition::Owned,
        ));
        Ok(())
    }

    /// Re-reads one tagged Block Storage volume.
    pub(super) async fn re_read_block_volume(
        &self,
        volume_id: &str,
        resources: &mut FreshResources,
    ) {
        let reference = ResourceRef::block_volume(volume_id, self.scope.zone.clone());
        let volume = match self.provider.get_block_volume(&reference).await {
            Ok(volume) => volume,
            Err(SweepError::NotFound) => return,
            Err(error) => {
                resources.failures.push(ResidualResource::new(
                    reference,
                    format!("block volume re-read failed: {error}"),
                ));
                return;
            }
        };
        if !self.in_scope(&volume.project_id, &volume.zone)
            || !identity_matches(&volume.tags, self.identity)
        {
            return;
        }
        resources.volumes.push((
            ResourceRef::block_volume(&volume.id, &self.scope.zone),
            Disposition::Owned,
        ));
    }

    /// Re-reads one tagged Instances API volume.
    pub(super) async fn re_read_instance_volume(
        &self,
        volume_id: &str,
        resources: &mut FreshResources,
    ) {
        let reference = ResourceRef::instance_volume(volume_id, self.scope.zone.clone());
        let volume = match self.provider.get_instance_volume(&reference).await {
            Ok(volume) => volume,
            Err(SweepError::NotFound) => return,
            Err(error) => {
                resources.failures.push(ResidualResource::new(
                    reference,
                    format!("instance volume re-read failed: {error}"),
                ));
                return;
            }
        };
        if !self.in_scope(&volume.project, &volume.zone)
            || !identity_matches(&volume.tags, self.identity)
        {
            return;
        }
        let family = match self.resolve_attachment_family(&volume).await {
            Ok(family) => family,
            Err(cause) => {
                resources
                    .failures
                    .push(ResidualResource::new(reference, cause));
                return;
            }
        };
        resources
            .volumes
            .push((self.volume_ref(&volume.id, family), Disposition::Owned));
    }

    /// Re-reads one tagged dynamic public address.
    pub(super) async fn re_read_ip(&self, ip_id: &str, resources: &mut FreshResources) {
        let reference = ResourceRef::public_ip(ip_id, self.scope.zone.clone(), true);
        let resource = ResourceRef::public_ip(ip_id, &self.scope.zone, true);
        let ip = match self.provider.get_ip(&resource).await {
            Ok(ip) => ip,
            Err(SweepError::NotFound) => return,
            Err(error) => {
                resources.failures.push(ResidualResource::new(
                    reference,
                    format!("public IP re-read failed: {error}"),
                ));
                return;
            }
        };
        if !self.ip_matches(&ip) {
            return;
        }
        resources.ips.push((
            ResourceRef::public_ip(&ip.id, &self.scope.zone, true),
            Disposition::Owned,
        ));
    }

    /// Reports whether a re-read public IP is dynamic and belongs to this run.
    fn ip_matches(&self, ip: &PublicIpModel) -> bool { ip_owned(ip, self.scope, self.identity) }

    /// Reports whether reported project and zone belong to the run's scope.
    fn in_scope(&self, project: &str, zone: &str) -> bool {
        scope_matches(project, zone, &self.scope.project_id, &self.scope.zone)
    }

    /// Builds a volume reference for `id` under `family`.
    fn volume_ref(&self, id: &str, family: StorageFamily) -> ResourceRef {
        match family {
            StorageFamily::Block => ResourceRef::block_volume(id, &self.scope.zone),
            StorageFamily::Instance => ResourceRef::instance_volume(id, &self.scope.zone),
        }
    }

    /// Tags an attached dynamic public IP, recording a non-fatal warning.
    async fn tag_attached_ip(&self, resource: &ResourceRef, resources: &mut FreshResources) {
        let tags = self.identity.tags();
        if let Err(error) = self.provider.tag_ip(resource, &tags).await {
            resources.warnings.push(format!(
                "attached public IP {} could not be tagged: {error}",
                resource.id()
            ));
        }
    }

    /// Tags a volume where supported, recording a non-fatal warning on refusal.
    async fn tag_volume(&self, resource: &ResourceRef, resources: &mut FreshResources) {
        let tags = self.identity.tags();
        let result = match resource.storage_family() {
            Some(StorageFamily::Block) => self.provider.tag_block_volume(resource, &tags).await,
            Some(StorageFamily::Instance) => {
                self.provider.tag_instance_volume(resource, &tags).await
            }
            None => Ok(()),
        };
        if let Err(error) = result {
            resources.warnings.push(format!(
                "root volume {} could not be tagged: {error}",
                resource.id()
            ));
        }
    }
}
