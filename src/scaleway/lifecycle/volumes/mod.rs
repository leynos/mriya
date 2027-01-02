//! Instances API volume reads, listings, deletion, presence, and detachment.

use std::collections::HashMap;

use super::{
    api::{
        LIST_PAGE_SIZE,
        ListQuery,
        Operation,
        checked_json,
        checked_response,
        collect_pages,
        request_error,
    },
    models::{InstanceVolumeList, InstanceVolumeResponse, Presence, VolumeModel},
    records::{is_confirmed_owned, recorded_volume},
    volume_attach::VolumePatchContext,
    volume_types::{INSTANCE_VOLUME_TYPES, InstanceVolumeType},
};
use crate::{
    backend::InstanceHandle,
    ownership::{ResourceKind, ResourceLedger, ResourceRef, StorageFamily},
    scaleway::{
        ScalewayBackend,
        ScalewayBackendError,
        volume::{UpdateInstanceVolumesRequest, VolumeAttachment},
    },
};

impl ScalewayBackend {
    /// Reads one Instances API volume.
    ///
    /// # Errors
    ///
    /// Returns a classified provider error; a 404 becomes
    /// [`ScalewayBackendError::NotFound`].
    pub(in crate::scaleway) async fn get_instance_volume(
        &self,
        resource: &ResourceRef,
    ) -> Result<VolumeModel, ScalewayBackendError> {
        let response = self
            .volume_call(reqwest::Method::GET, resource, Operation("get volume"))
            .await?;
        let parsed: InstanceVolumeResponse = response
            .json()
            .await
            .map_err(|error| request_error(Operation("get volume"), &error))?;
        Ok(parsed.volume)
    }

    /// Sends one authenticated request to a volume endpoint.
    async fn volume_call(
        &self,
        method: reqwest::Method,
        resource: &ResourceRef,
        operation: Operation,
    ) -> Result<reqwest::Response, ScalewayBackendError> {
        checked_response(operation, self.volume_endpoint(method, resource)).await
    }

    /// Builds an authenticated request against one volume's endpoint.
    fn volume_endpoint(
        &self,
        method: reqwest::Method,
        resource: &ResourceRef,
    ) -> reqwest::RequestBuilder {
        let url = self.instance_zone_url(resource.zone(), &format!("volumes/{}", resource.id()));
        self.authorized(self.http_client.request(method, &url))
    }

    /// Lists Instances API volumes in `zone`, optionally keeping only those
    /// tagged `tag`. Pages are collected first and filtered locally
    /// afterwards, so a page with no matching volume cannot end pagination.
    ///
    /// # Errors
    ///
    /// Returns the first page failure, or a provider error when pagination does
    /// not terminate.
    pub(in crate::scaleway) async fn list_instance_volumes(
        &self,
        query: ListQuery<'_>,
    ) -> Result<Vec<VolumeModel>, ScalewayBackendError> {
        let volumes = self
            .list_instance_volumes_for_types(query, INSTANCE_VOLUME_TYPES)
            .await?;
        Ok(filter_instance_volumes(volumes, query))
    }

    /// Lists volumes of each requested provider type and merges the results.
    ///
    /// Scaleway defaults the `volume_type` filter to `l_ssd` when it is absent,
    /// so a single unfiltered listing silently omits every `b_ssd` volume. A
    /// fallback presence check that missed a surviving `b_ssd` volume would
    /// report it absent and let cleanup clear its record.
    async fn list_instance_volumes_for_types(
        &self,
        query: ListQuery<'_>,
        volume_types: &[InstanceVolumeType],
    ) -> Result<Vec<VolumeModel>, ScalewayBackendError> {
        let mut volumes: Vec<VolumeModel> = Vec::new();
        for volume_type in volume_types {
            let page_items = collect_pages(Operation("list volumes"), |page| {
                self.fetch_instance_volume_page(query, page, *volume_type)
            })
            .await?;
            Self::merge_volumes(&mut volumes, page_items);
        }
        Ok(volumes)
    }

    /// Adds `page_items` to `volumes`, ignoring identifiers already present.
    ///
    /// Each provider volume type is listed separately; a volume the provider
    /// reports under more than one type must not be recorded twice.
    pub(super) fn merge_volumes(volumes: &mut Vec<VolumeModel>, page_items: Vec<VolumeModel>) {
        let mut seen: std::collections::HashSet<String> =
            volumes.iter().map(|volume| volume.id.clone()).collect();
        for volume in page_items {
            if seen.insert(volume.id.clone()) {
                volumes.push(volume);
            }
        }
    }

    /// Fetches one page of [`ScalewayBackend::list_instance_volumes`].
    async fn fetch_instance_volume_page(
        &self,
        query: ListQuery<'_>,
        page: u32,
        volume_type: InstanceVolumeType,
    ) -> Result<Vec<VolumeModel>, ScalewayBackendError> {
        let url = self.instance_zone_url(query.zone, "volumes");
        let page_text = page.to_string();
        let mut request = self.authorized(self.http_client.get(&url)).query(&[
            ("project", query.project_id),
            ("per_page", &LIST_PAGE_SIZE.to_string()),
            ("page", &page_text),
            ("volume_type", volume_type.as_str()),
        ]);
        if let Some(filter) = query.tag {
            request = request.query(&[("tags", filter)]);
        }

        let response: InstanceVolumeList = checked_json(Operation("list volumes"), request).await?;
        Ok(response.volumes)
    }

    /// Deletes an Instances API volume.
    ///
    /// # Errors
    ///
    /// Returns a classified provider error; the caller verifies absence.
    pub(in crate::scaleway) async fn delete_instance_volume(
        &self,
        resource: &ResourceRef,
    ) -> Result<(), ScalewayBackendError> {
        self.volume_call(
            reqwest::Method::DELETE,
            resource,
            Operation("delete volume"),
        )
        .await?;
        Ok(())
    }

    /// Checks whether a recorded Instances API volume still exists.
    ///
    /// # Errors
    ///
    /// Returns the provider failure that prevented the check.
    pub(in crate::scaleway) async fn instance_volume_presence(
        &self,
        resource: &ResourceRef,
        project_id: &str,
    ) -> Result<Presence<VolumeModel>, ScalewayBackendError> {
        let zone = resource.zone();
        match self.get_instance_volume(resource).await {
            Ok(volume) if volume.id == resource.id() => {
                ensure_volume_scope(&volume, zone, project_id)?;
                Ok(Presence::Present(volume))
            }
            Ok(volume) => Err(ScalewayBackendError::Provider {
                message: format!(
                    "get volume returned {}, but {} was requested",
                    volume.id,
                    resource.id()
                ),
            }),
            Err(ScalewayBackendError::NotFound { .. }) => {
                // Unfiltered on purpose: a row whose ID matches but whose zone
                // contradicts the record must be an error, not silently gone.
                let volumes = self
                    .list_instance_volumes_unfiltered(ListQuery {
                        zone,
                        project_id,
                        tag: None,
                    })
                    .await?;
                let Some(volume) = volumes
                    .into_iter()
                    .find(|volume| volume.id == resource.id())
                else {
                    return Ok(Presence::ConfirmedAbsent);
                };
                ensure_volume_scope(&volume, zone, project_id)?;
                Ok(Presence::Present(volume))
            }
            Err(error) => Err(error),
        }
    }

    /// Lists Instances API volumes without the local zone or tag filters.
    async fn list_instance_volumes_unfiltered(
        &self,
        query: ListQuery<'_>,
    ) -> Result<Vec<VolumeModel>, ScalewayBackendError> {
        self.list_instance_volumes_for_types(query, INSTANCE_VOLUME_TYPES)
            .await
    }

    /// Detaches every attached volume the ledger does not confirm as owned.
    ///
    /// The detach set is classified from this method's own latest read rather
    /// than from an earlier cleanup read: a cache attachment that commits in
    /// between is still removed, because the PATCH replaces the whole volume
    /// map. An unrecorded volume is preserved as well: the ledger cannot prove
    /// the run created it, and deleting it with the server would destroy the
    /// user's data.
    ///
    /// Verification re-reads the server and fails when any volume without
    /// confirmed ownership is still attached, so a successful return means the
    /// caller may delete the server without taking a preserved volume with it.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::VolumeDetachFailed`] when the provider
    /// rejects the update or a fresh read still reports an unconfirmed volume,
    /// and any read or identity failure before either map is used.
    pub(in crate::scaleway) async fn detach_volumes(
        &self,
        handle: &InstanceHandle,
        ledger: &ResourceLedger,
    ) -> Result<(), ScalewayBackendError> {
        // `scope` outlives the borrow: the ledger returns an owned copy, and the
        // project must remain alive for both teardown reads.
        let scope = ledger.scope();
        let project = scope.project_id.as_str();
        let server_resource = ResourceRef::server(&handle.id, &handle.zone);
        let (_server, attachments) = self
            .get_server_for_teardown(&server_resource, project)
            .await?;
        let detached = unconfirmed_volume_ids(&attachments, ledger, &handle.zone);
        if !detached.is_empty() {
            let request = UpdateInstanceVolumesRequest {
                volumes: confirmed_attachment_map(&attachments, ledger, &handle.zone),
            };
            let first = detached.first().map_or("", String::as_str);
            self.patch_instance_volumes(handle, &request, VolumePatchContext::detach(first))
                .await?;
        }

        let (_refreshed, remaining_attachments) = self
            .get_server_for_teardown(&server_resource, project)
            .await?;
        if let Some(remaining) = remaining_attachments
            .values()
            .find(|volume| !is_confirmed_owned(ledger, volume, &handle.zone))
        {
            return Err(ScalewayBackendError::VolumeDetachFailed {
                volume_id: remaining.id.clone(),
                instance_id: handle.id.clone(),
                status: 0,
                message: String::from(
                    "a volume without confirmed ownership is still attached after the update",
                ),
            });
        }

        Ok(())
    }
}

/// Returns the identifiers of the volumes the ledger does not confirm as
/// owned.
fn unconfirmed_volume_ids(
    attachments: &HashMap<String, VolumeModel>,
    ledger: &ResourceLedger,
    zone: &str,
) -> Vec<String> {
    attachments
        .values()
        .filter(|volume| !is_confirmed_owned(ledger, volume, zone))
        .map(|volume| volume.id.clone())
        .collect()
}

/// Rebuilds the replacement map with only the volumes the run owns.
///
/// The Instances API replaces the whole map, so every confirmed-owned entry
/// must be resent in full, including the root at index `"0"` and the family
/// its ledger record belongs to. The ledger's recorded family and kind win
/// over the refreshed response because the provider can omit `volume_type`
/// for an SBS volume, and older journals can omit the optional family field:
/// classifying that omission as a local volume would omit the required type
/// and make the provider reject the detach.
fn confirmed_attachment_map(
    attachments: &HashMap<String, VolumeModel>,
    ledger: &ResourceLedger,
    zone: &str,
) -> HashMap<String, VolumeAttachment> {
    let mut volumes = HashMap::new();
    for (index, volume) in attachments {
        if !is_confirmed_owned(ledger, volume, zone) {
            continue;
        }
        let family = recorded_volume(ledger, &volume.id).map_or_else(
            || volume.storage_family(),
            |entry| recorded_family(&entry.resource),
        );
        volumes.insert(
            index.clone(),
            VolumeAttachment::new(volume.id.clone(), index == "0", family),
        );
    }
    volumes
}

/// Returns the storage family an owned volume record belongs to.
///
/// The optional family field is preferred; when an older record omitted it,
/// the recorded resource kind still names the API that owns the volume.
fn recorded_family(resource: &ResourceRef) -> StorageFamily {
    resource
        .storage_family()
        .unwrap_or_else(|| match resource.kind() {
            ResourceKind::BlockVolume => StorageFamily::Block,
            _ => StorageFamily::Instance,
        })
}

#[cfg(test)]
mod attachment_tests;
pub(super) mod deadline;
mod tag;

/// Applies the local zone and tag filters to a volume listing.
fn filter_instance_volumes(
    mut volumes: Vec<VolumeModel>,
    query: ListQuery<'_>,
) -> Vec<VolumeModel> {
    volumes.retain(|volume| {
        let in_zone = volume.zone.trim().is_empty() || volume.zone == query.zone;
        let has_tag = query
            .tag
            .is_none_or(|wanted| volume.tags.iter().any(|t| t == wanted));
        in_zone && has_tag
    });
    volumes
}

/// Rejects a volume whose reported zone or project contradicts the record.
///
/// An omitted field is accepted, because the request URL and query already
/// scope the call; a contradicting one means the identifier names a different
/// volume, which must never be deleted on this record's authority.
fn ensure_volume_scope(
    volume: &VolumeModel,
    expected_zone: &str,
    expected_project: &str,
) -> Result<(), ScalewayBackendError> {
    if !volume.zone.trim().is_empty() && volume.zone != expected_zone {
        return Err(ScalewayBackendError::Provider {
            message: format!(
                "volume {} is in zone {zone}, but {expected_zone} was requested",
                volume.id,
                zone = volume.zone
            ),
        });
    }
    if !volume.project.trim().is_empty() && volume.project != expected_project {
        return Err(ScalewayBackendError::Provider {
            message: format!(
                "volume {} is in project {project}, but {expected_project} was requested",
                volume.id,
                project = volume.project
            ),
        });
    }
    Ok(())
}
