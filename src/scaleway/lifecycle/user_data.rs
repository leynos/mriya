//! Cloud-init user-data upload for a created Scaleway instance.
//!
//! The Instances API rejects `cloud_init` on the create-server body, so the
//! payload is applied separately. The v1 user-data endpoint accepts the
//! payload as raw text, which is what cloud-init consumes, and answers with an
//! empty 2xx response.
//!
//! The upload must happen before the instance is powered on. The provider
//! returns a newly created server stopped, and the create workflow uploads
//! before attaching the cache volume and requesting power-on, so cloud-init
//! sees the payload on first boot. Nothing persistent is attached when this
//! call runs, which is what makes a failed upload safe to roll back by
//! deleting the server.

use super::super::{ScalewayBackend, ScalewayBackendError};
use crate::backend::InstanceHandle;

/// Key the provider stores cloud-init user-data under.
const CLOUD_INIT_KEY: &str = "cloud-init";

impl ScalewayBackend {
    /// Uploads `user_data` as the instance's cloud-init user-data.
    ///
    /// The body is sent verbatim with `Content-Type: text/plain`, because the
    /// v1 endpoint does not accept a JSON envelope for this key. Any 2xx
    /// response is success and its body is not read, matching the endpoint's
    /// documented empty response.
    ///
    /// # Errors
    ///
    /// A request that fails before producing a response, such as a connection
    /// error or an elapsed timeout, returns
    /// [`ScalewayBackendError::Provider`]. A non-2xx response returns
    /// [`ScalewayBackendError::UserDataFailed`], naming the instance and
    /// carrying the provider's response text.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // The payload reaches the provider unchanged.
    /// backend
    ///     .set_cloud_init_user_data(&handle, "#cloud-config\npackages: [jq]\n")
    ///     .await?;
    ///
    /// // A rejected upload names the instance that has no user-data.
    /// let err = backend
    ///     .set_cloud_init_user_data(&handle, "not accepted")
    ///     .await
    ///     .unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::UserDataFailed { .. }));
    /// ```
    pub(in crate::scaleway) async fn set_cloud_init_user_data(
        &self,
        handle: &InstanceHandle,
        user_data: &str,
    ) -> Result<(), ScalewayBackendError> {
        let url = format!(
            "{}/zones/{}/servers/{}/user_data/{CLOUD_INIT_KEY}",
            self.instance_api_base, handle.zone, handle.id,
        );

        let response = self
            .http_client
            .patch(&url)
            .header("X-Auth-Token", &self.config.secret_key)
            .header("Content-Type", "text/plain")
            .timeout(super::HTTP_TIMEOUT)
            .body(user_data.to_owned())
            .send()
            .await
            .map_err(|err| ScalewayBackendError::Provider {
                message: err.to_string(),
            })?;

        let status = response.status();
        if status.is_success() {
            return Ok(());
        }

        let body = response.text().await.unwrap_or_default();
        // An empty rejection still has to tell an operator what happened, so
        // the status stands in for the absent response text.
        let message = if body.is_empty() {
            format!("the provider reported {status} with no response body")
        } else {
            body
        };
        Err(ScalewayBackendError::UserDataFailed {
            instance_id: handle.id.clone(),
            message,
        })
    }
}
