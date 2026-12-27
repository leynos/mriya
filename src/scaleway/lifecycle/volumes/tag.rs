//! Tagging an Instances API volume with the production run identity.

use super::super::{
    api::{Operation, checked_json},
    models::InstanceVolumeResponse,
};
use crate::scaleway::{ScalewayBackend, ScalewayBackendError};

impl ScalewayBackend {
    /// Replaces an Instances API volume's tags with the production identity.
    ///
    /// # Errors
    ///
    /// Returns a classified provider error when the provider refuses or the
    /// response names a different volume.
    pub(in crate::scaleway) async fn tag_instance_volume(
        &self,
        zone: &str,
        volume_id: &str,
        tags: &[String],
    ) -> Result<(), ScalewayBackendError> {
        let url = self.instance_zone_url(zone, &format!("volumes/{volume_id}"));
        let request = self
            .authorized(self.http_client.patch(&url))
            .json(&serde_json::json!({ "tags": tags }));
        let response: InstanceVolumeResponse =
            checked_json(Operation("tag volume"), request).await?;
        if response.volume.id != volume_id {
            return Err(ScalewayBackendError::Provider {
                message: format!(
                    "tag volume returned {}, but {volume_id} was requested",
                    response.volume.id
                ),
            });
        }
        Ok(())
    }
}
