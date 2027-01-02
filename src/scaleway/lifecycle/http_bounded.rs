//! Deadline-bounded instance listing for readiness polling.
//!
//! The readiness wait passes its own cutoff into this read so pagination and
//! each page request or body read cannot outlast the readiness budget.

use reqwest::Method;
use tokio::time::Instant;

use super::{
    super::{ScalewayBackend, ScalewayBackendError},
    deadline::has_expired,
    http::{
        BodyReadFailure,
        ListInstancesResponse,
        ResponseError,
        checked_response,
        decode_error,
        decode_json,
        read_body,
    },
};
use crate::backend::InstanceHandle;

impl ScalewayBackend {
    /// Lists the selected instance within `deadline`.
    ///
    /// Pagination and each page request are bounded by `deadline` so a
    /// readiness read cannot outlast its cutoff. Returns `None` when the
    /// deadline closed before a complete listing was observed, or when the
    /// listing yielded no matching server.
    pub(in crate::scaleway) async fn list_instance_before(
        &self,
        handle: &InstanceHandle,
        deadline: Instant,
    ) -> Result<Option<super::create::CreatedServer>, ScalewayBackendError> {
        let url = self.instance_url(&format!("/zones/{}/servers", handle.zone));
        let mut page = 1_u32;
        let mut last_server = None;
        loop {
            if has_expired(deadline) {
                return Ok(None);
            }
            let request = self
                .request(Method::GET, &url)
                .query(&[("servers", handle.id.as_str()), ("per_page", "1")])
                .query(&[("page", page)]);
            let response = tokio::time::timeout_at(deadline, checked_response(request))
                .await
                .map_err(|_| ScalewayBackendError::Provider {
                    message: String::from("list instance request exceeded the readiness deadline"),
                })?
                .map_err(ResponseError::into_provider)?;
            let body = tokio::time::timeout_at(deadline, read_body(response))
                .await
                .map_err(|_| ScalewayBackendError::Provider {
                    message: String::from("list instance body exceeded the readiness deadline"),
                })?
                .map_err(BodyReadFailure::into_provider)?;
            let mut result = decode_json::<ListInstancesResponse>(&body)
                .map_err(|error| decode_error(&error))?;
            if result.servers.is_empty() {
                return Ok(last_server);
            }
            last_server = result.servers.pop();
            page += 1;
        }
    }
}
