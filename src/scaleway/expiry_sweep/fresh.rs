//! Fresh provider re-reads for one expired production run.

use std::collections::HashMap;

use super::FreshResources;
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
        run_identity::{RunIdentity, parse_production_tags},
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
        self.tag_volume(&root.id, root_family, resources).await;
        resources.volumes.push((
            volume_ref(&root.id, &self.scope.zone, root_family),
            Disposition::Owned,
        ));
        for (index, volume) in attachments {
            if index == "0" {
                continue;
            }
            let family = self.resolve_attachment_family(volume).await?;
            let disposition = if identity_matches(&volume.tags, self.identity) {
                Disposition::Owned
            } else {
                Disposition::Retained
            };
            resources.volumes.push((
                volume_ref(&volume.id, &self.scope.zone, family),
                disposition,
            ));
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
            let fresh = match self.backend.get_ip(&self.scope.zone, &ip.id).await {
                Ok(fresh) => fresh,
                Err(ScalewayBackendError::NotFound { .. }) => continue,
                Err(error) => {
                    return Err(format!(
                        "attached public IP {} could not be re-read: {error}",
                        ip.id
                    ));
                }
            };
            if !fresh.dynamic || !self.scope_matches(&fresh.project, &fresh.zone) {
                return Err(format!(
                    "attached public IP {} no longer matches the server scope",
                    ip.id
                ));
            }
            match parse_production_tags(&fresh.tags) {
                Ok(None) => self.tag_attached_ip(&fresh.id, resources).await,
                Ok(Some(parsed)) if !parsed_matches(&parsed, self.identity) => {
                    return Err(format!(
                        "attached public IP {} carries conflicting production tags",
                        fresh.id
                    ));
                }
                Err(error) => {
                    return Err(format!(
                        "attached public IP {} tags could not be parsed: {error}",
                        fresh.id
                    ));
                }
                Ok(Some(_)) => {}
            }
            resources.ips.push((
                ResourceRef::public_ip(&fresh.id, &self.scope.zone, true),
                Disposition::Owned,
            ));
        }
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

    /// Reports whether reported project and zone belong to the run's scope.
    ///
    /// A response that omits either field is not evidence of a mismatch, so
    /// only a non-blank value that differs from the scope rejects the resource.
    fn scope_matches(&self, project: &str, zone: &str) -> bool {
        let project_ok = project.trim().is_empty() || project == self.scope.project_id;
        let zone_ok = zone.trim().is_empty() || zone == self.scope.zone;
        project_ok && zone_ok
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

/// Reports whether tags carry exactly `identity`'s production tag pair.
fn identity_matches(tags: &[String], identity: &RunIdentity) -> bool {
    let Ok(Some(parsed)) = parse_production_tags(tags) else {
        return false;
    };
    parsed_matches(&parsed, identity)
}

/// Reports whether a parsed identity equals `identity`.
fn parsed_matches(parsed: &crate::scaleway::ParsedRunIdentity, identity: &RunIdentity) -> bool {
    parsed.run_tag == identity.run_tag()
        && parsed.expires_at_epoch_secs == identity.expires_at_epoch_secs()
}

/// Builds a volume reference for `id` in `zone` under `family`.
fn volume_ref(id: &str, zone: &str, family: StorageFamily) -> ResourceRef {
    match family {
        StorageFamily::Block => ResourceRef::block_volume(id, zone),
        StorageFamily::Instance => ResourceRef::instance_volume(id, zone),
    }
}
