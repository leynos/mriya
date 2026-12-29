//! Fresh provider re-reads for one expired production run.

use std::collections::HashMap;

use super::{
    FreshResources,
    fresh_support::{
        attachment_disposition,
        field_matches,
        identity_matches,
        parse_tags_for,
        parsed_matches,
        volume_ref,
    },
};
use crate::{
    cleanup::ResidualResource,
    ownership::{AllocationScope, Disposition, ResourceRef, StorageFamily},
    scaleway::{
        ScalewayBackend,
        ScalewayBackendError,
        lifecycle::{
            models::{PublicIpModel, ServerModel, VolumeModel},
            records::resolve_storage_family,
        },
        run_identity::RunIdentity,
    },
};

/// Shared context for re-reading one run's candidate resources.
pub(super) struct FreshReader<'a> {
    /// Provider backend used for re-reads and best-effort tagging.
    backend: &'a ScalewayBackend,
    /// Allocation scope the run belongs to.
    scope: &'a AllocationScope,
    /// Expected production identity.
    identity: &'a RunIdentity,
}

impl<'a> FreshReader<'a> {
    /// Creates a reader bounded to one run's scope and identity.
    pub(super) const fn new(
        backend: &'a ScalewayBackend,
        scope: &'a AllocationScope,
        identity: &'a RunIdentity,
    ) -> Self {
        Self {
            backend,
            scope,
            identity,
        }
    }

    /// Re-reads one server and its verified attachments.
    pub(super) async fn re_read_server(&self, server_id: &str, resources: &mut FreshResources) {
        let resource = ResourceRef::server(server_id, self.scope.zone.clone());
        let (server, attachments) = match self
            .backend
            .get_server_for_teardown(&resource, &self.scope.project_id)
            .await
        {
            Ok(found) => found,
            Err(ScalewayBackendError::NotFound { .. }) => return,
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
        if self.needs_tagging(&root.tags, &root.id, "root volume")? {
            self.tag_volume(&root.id, root_family, resources).await;
        }
        resources.volumes.push((
            volume_ref(&root.id, &self.scope.zone, root_family),
            Disposition::Owned,
        ));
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
            let reference = volume_ref(&volume.id, &self.scope.zone, family);
            let disposition = attachment_disposition(volume, self.identity);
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
        resolve_storage_family(self.backend, self.scope, &volume.id)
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
        let fresh = match self.backend.get_ip(&self.scope.zone, ip_id).await {
            Ok(fresh) => fresh,
            Err(ScalewayBackendError::NotFound { .. }) => return Ok(()),
            Err(error) => {
                return Err(format!(
                    "attached public IP {ip_id} could not be re-read: {error}"
                ));
            }
        };
        if !fresh.dynamic || !self.scope_matches(&fresh.project, &fresh.zone) {
            return Err(format!(
                "attached public IP {ip_id} no longer matches the server scope"
            ));
        }
        if self.needs_tagging(&fresh.tags, &fresh.id, "attached public IP")? {
            self.tag_attached_ip(&fresh.id, resources).await;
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
        let volume = match self.backend.get_block_volume(&reference).await {
            Ok(volume) => volume,
            Err(ScalewayBackendError::NotFound { .. }) => return,
            Err(error) => {
                resources.failures.push(ResidualResource::new(
                    reference,
                    format!("block volume re-read failed: {error}"),
                ));
                return;
            }
        };
        if !self.scope_matches(&volume.project_id, &volume.zone)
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
        let volume = match self.backend.get_instance_volume(&reference).await {
            Ok(volume) => volume,
            Err(ScalewayBackendError::NotFound { .. }) => return,
            Err(error) => {
                resources.failures.push(ResidualResource::new(
                    reference,
                    format!("instance volume re-read failed: {error}"),
                ));
                return;
            }
        };
        if !self.scope_matches(&volume.project, &volume.zone)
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
        resources.volumes.push((
            volume_ref(&volume.id, &self.scope.zone, family),
            Disposition::Owned,
        ));
    }

    /// Re-reads one tagged dynamic public address.
    pub(super) async fn re_read_ip(&self, ip_id: &str, resources: &mut FreshResources) {
        let reference = ResourceRef::public_ip(ip_id, self.scope.zone.clone(), true);
        let ip = match self.backend.get_ip(&self.scope.zone, ip_id).await {
            Ok(ip) => ip,
            Err(ScalewayBackendError::NotFound { .. }) => return,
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
    fn ip_matches(&self, ip: &PublicIpModel) -> bool {
        ip.dynamic
            && self.scope_matches(&ip.project, &ip.zone)
            && identity_matches(&ip.tags, self.identity)
    }

    /// Reports whether a resource has no production tags and needs tagging.
    ///
    /// Conflicting tags are an error because the sweep must never overwrite
    /// tags that establish a different run's ownership.
    fn needs_tagging(&self, tags: &[String], id: &str, label: &str) -> Result<bool, String> {
        match parse_tags_for(tags, id, label)? {
            None => Ok(true),
            Some(parsed) if !parsed_matches(&parsed, self.identity) => {
                Err(format!("{label} {id} carries conflicting production tags"))
            }
            Some(_) => Ok(false),
        }
    }

    /// Reports whether reported project and zone belong to the run's scope.
    fn scope_matches(&self, project: &str, zone: &str) -> bool {
        field_matches(project, &self.scope.project_id) && field_matches(zone, &self.scope.zone)
    }

    /// Tags an attached dynamic public IP, recording a non-fatal warning.
    async fn tag_attached_ip(&self, ip_id: &str, resources: &mut FreshResources) {
        let tags = self.identity.tags();
        if let Err(error) = self.backend.tag_ip(&self.scope.zone, ip_id, &tags).await {
            resources.warnings.push(format!(
                "attached public IP {ip_id} could not be tagged: {error}"
            ));
        }
    }

    /// Tags a volume where supported, recording a non-fatal warning on refusal.
    async fn tag_volume(
        &self,
        volume_id: &str,
        family: StorageFamily,
        resources: &mut FreshResources,
    ) {
        let tags = self.identity.tags();
        let result = match family {
            StorageFamily::Block => {
                self.backend
                    .tag_block_volume(&self.scope.zone, volume_id, &tags)
                    .await
            }
            StorageFamily::Instance => {
                self.backend
                    .tag_instance_volume(&self.scope.zone, volume_id, &tags)
                    .await
            }
        };
        if let Err(error) = result {
            resources.warnings.push(format!(
                "root volume {volume_id} could not be tagged: {error}"
            ));
        }
    }
}
