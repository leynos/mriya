//! Block Storage API volume reads, listings, deletion, and idle waiting.

use tokio::time::sleep;

use super::{
    api::{LIST_PAGE_SIZE, ListQuery, Operation, checked_json, checked_response, collect_pages},
    deadline::{has_passed, pause_until_after},
    instances::ExpectedScope,
    models::{BlockVolumeList, BlockVolumeModel, Presence},
};
use crate::{
    ownership::ResourceRef,
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

impl ScalewayBackend {
    /// Reads one Block Storage volume.
    ///
    /// # Errors
    ///
    /// Returns a classified provider error; a 404 becomes
    /// [`ScalewayBackendError::NotFound`].
    pub(in crate::scaleway) async fn get_block_volume(
        &self,
        resource: &ResourceRef,
    ) -> Result<BlockVolumeModel, ScalewayBackendError> {
        // The Block Storage v1 endpoint returns the volume object at the top
        // level; there is no `volume` wrapper to unwrap.
        checked_json(
            Operation("get block volume"),
            self.block_volume_endpoint(reqwest::Method::GET, resource),
        )
        .await
    }

    /// Builds an authenticated request against one Block Storage volume.
    fn block_volume_endpoint(
        &self,
        method: reqwest::Method,
        resource: &ResourceRef,
    ) -> reqwest::RequestBuilder {
        let url = self.block_zone_url(resource.zone(), &format!("volumes/{}", resource.id()));
        self.authorized(self.http_client.request(method, &url))
    }

    /// Lists Block Storage volumes in `zone`, optionally keeping only those
    /// tagged `tag`. Pages are collected first and filtered locally
    /// afterwards, so a page with no matching volume cannot end pagination.
    ///
    /// # Errors
    ///
    /// Returns the first page failure, or a provider error when pagination does
    /// not terminate.
    pub(in crate::scaleway) async fn list_block_volumes(
        &self,
        query: ListQuery<'_>,
    ) -> Result<Vec<BlockVolumeModel>, ScalewayBackendError> {
        let page_items = collect_pages(Operation("list block volumes"), |page| {
            self.fetch_block_volume_page(query, page)
        })
        .await?;
        Ok(page_items
            .into_iter()
            .filter(|volume| volume.zone.trim().is_empty() || volume.zone == query.zone)
            .filter(|volume| {
                volume.project_id.trim().is_empty() || volume.project_id == query.project_id
            })
            .filter(|volume| {
                query
                    .tag
                    .is_none_or(|wanted| volume.tags.iter().any(|t| t == wanted))
            })
            .collect())
    }

    /// Fetches one page of [`ScalewayBackend::list_block_volumes`].
    async fn fetch_block_volume_page(
        &self,
        query: ListQuery<'_>,
        page: u32,
    ) -> Result<Vec<BlockVolumeModel>, ScalewayBackendError> {
        let url = self.block_zone_url(query.zone, "volumes");
        let page_text = page.to_string();
        let mut request = self.authorized(self.http_client.get(&url)).query(&[
            ("project_id", query.project_id),
            ("page_size", &LIST_PAGE_SIZE.to_string()),
            ("page", &page_text),
        ]);
        if let Some(filter) = query.tag {
            request = request.query(&[("tags", filter)]);
        }

        let response: BlockVolumeList =
            checked_json(Operation("list block volumes"), request).await?;
        Ok(response.volumes)
    }

    /// Replaces a Block Storage volume's tags with the production identity.
    ///
    /// # Errors
    ///
    /// Returns a classified provider error when the provider refuses or the
    /// response names a different volume.
    pub(in crate::scaleway) async fn tag_block_volume(
        &self,
        zone: &str,
        volume_id: &str,
        tags: &[String],
    ) -> Result<(), ScalewayBackendError> {
        let url = self.block_zone_url(zone, &format!("volumes/{volume_id}"));
        let request = self
            .authorized(self.http_client.patch(&url))
            .json(&serde_json::json!({ "tags": tags }));
        let volume: BlockVolumeModel = checked_json(Operation("tag block volume"), request).await?;
        if volume.id != volume_id {
            return Err(ScalewayBackendError::Provider {
                message: format!(
                    "tag block volume returned {}, but {volume_id} was requested",
                    volume.id
                ),
            });
        }
        Ok(())
    }

    /// Deletes a Block Storage volume.
    ///
    /// # Errors
    ///
    /// Returns a classified provider error; the caller verifies absence.
    pub(in crate::scaleway) async fn delete_block_volume(
        &self,
        resource: &ResourceRef,
    ) -> Result<(), ScalewayBackendError> {
        checked_response(
            Operation("delete block volume"),
            self.block_volume_endpoint(reqwest::Method::DELETE, resource),
        )
        .await?;
        Ok(())
    }

    /// Checks whether a recorded Block Storage volume still exists.
    ///
    /// Absence is confirmed only by a successful listing, and the volume's
    /// zone and project must agree with the recorded scope. A row whose ID
    /// matches but whose scope contradicts the record is an error rather than a
    /// reason to report the volume gone.
    ///
    /// # Errors
    ///
    /// Returns the provider failure that prevented the check, including a
    /// scope contradiction.
    pub(in crate::scaleway) async fn block_volume_presence(
        &self,
        resource: &ResourceRef,
        project_id: &str,
    ) -> Result<Presence<BlockVolumeModel>, ScalewayBackendError> {
        let zone = resource.zone();
        let expected = ExpectedScope {
            zone,
            project: project_id,
        };
        match self.get_block_volume(resource).await {
            Ok(volume) if volume.id == resource.id() => {
                ensure_block_scope(&volume, expected)?;
                Ok(Presence::Present(volume))
            }
            Ok(volume) => Err(ScalewayBackendError::Provider {
                message: format!(
                    "get block volume returned {}, but {} was requested",
                    volume.id,
                    resource.id()
                ),
            }),
            Err(ScalewayBackendError::NotFound { .. }) => {
                let volumes = self
                    .list_block_volumes_unfiltered(ListQuery {
                        zone,
                        project_id,
                        tag: None,
                    })
                    .await?;
                let Some(matching) = volumes
                    .into_iter()
                    .find(|volume| volume.id == resource.id())
                else {
                    return Ok(Presence::ConfirmedAbsent);
                };
                ensure_block_scope(&matching, expected)?;
                Ok(Presence::Present(matching))
            }
            Err(error) => Err(error),
        }
    }

    /// Lists Block Storage volumes without applying the local zone or project
    /// filters, so a contradicting row is still visible to the presence check.
    async fn list_block_volumes_unfiltered(
        &self,
        query: ListQuery<'_>,
    ) -> Result<Vec<BlockVolumeModel>, ScalewayBackendError> {
        collect_pages(Operation("list block volumes"), |page| {
            self.fetch_block_volume_page(query, page)
        })
        .await
    }

    /// Waits until a Block Storage volume is no longer `in_use`.
    ///
    /// Deleting a volume that an instance still references is rejected by the
    /// provider, so cleanup waits for the reference to be released first. A
    /// volume that has already disappeared needs no wait.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::VolumeTimeout`] when the volume remains
    /// `in_use` through the backend's wait deadline, and any provider failure
    /// other than a 404.
    pub(in crate::scaleway) async fn wait_for_block_volume_idle(
        &self,
        resource: &ResourceRef,
    ) -> Result<(), ScalewayBackendError> {
        let deadline = self.wait_deadline();
        loop {
            ensure_volume_window(deadline, resource)?;
            match self.get_block_volume(resource).await {
                Ok(volume) if !volume.is_in_use() => return Ok(()),
                Ok(_) => {}
                Err(ScalewayBackendError::NotFound { .. }) => return Ok(()),
                Err(error) => return Err(error),
            }

            // The check precedes the sleep and the loop re-checks it before the
            // next GET: a request must not start after the polling window.
            let Some(delay) = pause_until_after(deadline, self.poll_interval) else {
                return Err(volume_timeout(resource));
            };
            // Never sleep past the deadline: the loop then re-checks it before
            // issuing another GET, so no probe starts outside the window.
            sleep(delay).await;
        }
    }
}

/// Fails with [`ScalewayBackendError::VolumeTimeout`] once the idle-polling
/// window has closed.
fn ensure_volume_window(
    deadline: tokio::time::Instant,
    resource: &ResourceRef,
) -> Result<(), ScalewayBackendError> {
    if has_passed(deadline) {
        return Err(volume_timeout(resource));
    }
    Ok(())
}

/// Builds the timeout error for a volume that stayed `in_use`.
fn volume_timeout(resource: &ResourceRef) -> ScalewayBackendError {
    ScalewayBackendError::VolumeTimeout {
        action: String::from("wait for the volume to leave in_use"),
        volume_id: resource.id().to_owned(),
    }
}

/// Rejects a Block Storage volume whose reported scope contradicts the record.
///
/// The Block Storage API reports both fields, so an omitted value is accepted
/// (and the request query already scopes the call), while a contradicting one
/// is a hard error: deleting a same-identifier volume from another project
/// would be catastrophic.
fn ensure_block_scope(
    volume: &BlockVolumeModel,
    expected: ExpectedScope<'_>,
) -> Result<(), ScalewayBackendError> {
    let zone_mismatch = !volume.zone.trim().is_empty() && volume.zone != expected.zone;
    let project_mismatch =
        !volume.project_id.trim().is_empty() && volume.project_id != expected.project;
    if zone_mismatch || project_mismatch {
        return Err(ScalewayBackendError::Provider {
            message: format!(
                "block volume {} is in zone {zone} project {project}, but {expected_zone} \
                 project {expected_project} was requested",
                volume.id,
                zone = volume.zone,
                project = volume.project_id,
                expected_zone = expected.zone,
                expected_project = expected.project
            ),
        });
    }
    Ok(())
}
