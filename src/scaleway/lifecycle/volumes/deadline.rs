//! Deadline-bounded Instances API volume listings.
//!
//! Reconciliation needs a full paginated listing across both provider volume
//! types within one deadline. The checks live inside the page and type loops so
//! a listing that becomes ready at or after expiry cannot be accepted, start
//! another page, or start the next volume type.

use std::future::Future;

use tokio::time::Instant;

use super::super::{
    api::{ListQuery, Operation, collect_pages_before},
    models::VolumeModel,
    volume_types::{INSTANCE_VOLUME_TYPES, InstanceVolumeType},
};
use crate::scaleway::{ScalewayBackend, ScalewayBackendError};

impl ScalewayBackend {
    /// Lists volumes of both provider types within `deadline`.
    ///
    /// Returns `Ok(None)` when the deadline closes before a complete listing
    /// was observed; a timely listing error still propagates unchanged.
    pub(in crate::scaleway) async fn list_instance_volumes_before(
        &self,
        query: ListQuery<'_>,
        deadline: Instant,
    ) -> Result<Option<Vec<VolumeModel>>, ScalewayBackendError> {
        let Some(volumes) = collect_volume_types_before(deadline, |volume_type, page| {
            self.fetch_instance_volume_page(query, page, volume_type)
        })
        .await?
        else {
            return Ok(None);
        };
        Ok(Some(super::filter_instance_volumes(volumes, query)))
    }
}

/// Collects every volume type within `deadline` for a testable fetch port.
pub(in crate::scaleway) async fn collect_volume_types_before<F, Fut>(
    deadline: Instant,
    mut fetch: F,
) -> Result<Option<Vec<VolumeModel>>, ScalewayBackendError>
where
    F: FnMut(InstanceVolumeType, u32) -> Fut,
    Fut: Future<Output = Result<Vec<VolumeModel>, ScalewayBackendError>>,
{
    let mut volumes = Vec::new();
    for volume_type in INSTANCE_VOLUME_TYPES {
        if Instant::now() >= deadline {
            return Ok(None);
        }
        let Some(page_items) = collect_pages_before(Operation("list volumes"), deadline, |page| {
            fetch(*volume_type, page)
        })
        .await?
        else {
            return Ok(None);
        };
        ScalewayBackend::merge_volumes(&mut volumes, page_items);
    }
    Ok(Some(volumes))
}
