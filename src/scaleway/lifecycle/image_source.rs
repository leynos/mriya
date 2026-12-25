//! Paged image-list fetches for one image source.
//!
//! The Instances API paginates its image list, so treating one SDK response
//! as the whole catalogue can miss a compatible image. This module follows
//! the list to its own end marker: an empty page. It is separate from
//! `image.rs` so the selection rules and the transport stay independently
//! readable and each file stays inside the module budget.

use std::future::Future;

use reqwest::Method;

use super::{
    super::ScalewayBackend,
    http::{ResponseError, checked_response, decode_error, decode_json, read_body},
    image_model::{Image, ImageListResponse},
};
use crate::{backend::InstanceRequest, scaleway::ScalewayBackendError};

/// Page size requested from the image list endpoint.
///
/// The Instances API accepts at most 100 and paginates by default, so a
/// selection that read only the first page could miss a compatible image.
const IMAGE_PAGE_SIZE: u32 = 100;

/// Fetches every page a source returns, stopping at the first empty page.
///
/// The API's own end marker is an empty page, so this never needs a total
/// count, which the pinned SDK does not expose. One request beyond the last
/// page is the cost of not trusting a total that may change mid-read.
pub(super) async fn collect_image_pages<Build, Fut>(
    build_page: Build,
) -> Result<Vec<Image>, ScalewayBackendError>
where
    Build: Fn(u32) -> Fut,
    Fut: Future<Output = Result<Vec<Image>, ScalewayBackendError>>,
{
    let mut images = Vec::new();
    let mut page = 1_u32;
    loop {
        let batch = build_page(page).await?;
        if batch.is_empty() {
            return Ok(images);
        }
        images.extend(batch);
        page += 1;
    }
}

/// Filters shared by every page request for one image source.
#[derive(Clone, Debug)]
pub(super) struct ImageFilters {
    /// Zone whose image catalogue is queried.
    zone: String,
    /// Project scope, absent for the public source.
    project: Option<String>,
    /// Organization scope, when configured.
    organization: Option<String>,
    /// Image label to match.
    label: String,
    /// Architecture to match.
    arch: String,
}

impl ImageFilters {
    /// The project-scoped source, or `None` when no project is configured.
    pub(super) fn project(request: &InstanceRequest) -> Option<Self> {
        if request.project_id.is_empty() {
            return None;
        }
        Some(Self {
            zone: request.zone.clone(),
            project: Some(request.project_id.clone()),
            organization: request.organisation_id.clone(),
            label: request.image_label.clone(),
            arch: request.architecture.clone(),
        })
    }

    /// The public source with the same label and architecture.
    pub(super) fn public(request: &InstanceRequest) -> Self {
        Self {
            zone: request.zone.clone(),
            project: None,
            organization: None,
            label: request.image_label.clone(),
            arch: request.architecture.clone(),
        }
    }

    /// Fetches every page of this source.
    pub(super) async fn fetch_all(
        &self,
        backend: &ScalewayBackend,
    ) -> Result<Vec<Image>, ScalewayBackendError> {
        collect_image_pages(|page| self.fetch_page(backend, page)).await
    }

    /// Fetches one page of this source through the substitutable HTTP
    /// boundary, so a loopback stub can prove the query path is read-only.
    async fn fetch_page(
        &self,
        backend: &ScalewayBackend,
        page: u32,
    ) -> Result<Vec<Image>, ScalewayBackendError> {
        let url = backend.instance_url(&format!("/zones/{}/images", self.zone));
        let mut params = vec![
            ("public", String::from("true")),
            ("name", self.label.clone()),
            ("arch", self.arch.clone()),
            ("per_page", IMAGE_PAGE_SIZE.to_string()),
            ("page", page.to_string()),
        ];
        if let Some(project) = &self.project {
            params.push(("project", project.clone()));
        }
        if let Some(organization) = &self.organization {
            params.push(("organization", organization.clone()));
        }
        let response = checked_response(backend.request(Method::GET, &url).query(&params))
            .await
            .map_err(ResponseError::into_provider)?;
        let bytes = read_body(response)
            .await
            .map_err(super::http::BodyReadFailure::into_provider)?;
        decode_json::<ImageListResponse>(&bytes)
            .map(|body| body.images)
            .map_err(|error| decode_error(&error))
    }
}
