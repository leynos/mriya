//! Runner helpers that point a backend at a loopback HTTP stub.
//!
//! These wrappers inject both configured API bases and bound the production
//! call separately from the script-completion wait.

use std::time::Duration;

use anyhow::{Context, Result};

use super::http_stub::{Reply, StubApi};
use crate::scaleway::{ScalewayBackend, ScalewayBackendError};

/// How the stub formats the base URLs it injects into the backend.
#[derive(Clone, Copy, Debug)]
pub(super) enum BaseStyle {
    /// Bases without a trailing slash, matching the production defaults.
    Plain,
    /// Bases ending in a slash, to prove URL joining produces one slash.
    TrailingSlash,
}

impl BaseStyle {
    /// The suffix appended to each base URL for this style.
    pub(super) const fn suffix(self) -> &'static str {
        match self {
            Self::Plain => "",
            Self::TrailingSlash => "/",
        }
    }
}

/// Runs `call` against a loopback API scripting `replies` in order.
///
/// The backend is pointed at the stub before `call` runs, so a wrapper that
/// formats its URL from `instance_api_base` reaches the stub while one that
/// hard-codes the production host fails to connect. The production call and
/// the script completion each have their own bounded wait, so a skipped
/// delegation cannot leave a test hanging. Both the call's result and the
/// captured requests are returned, letting each suite assert on what the
/// provider would have received. For example, a single 200 reply around an
/// attachment yields one captured PATCH request and `Ok(())`.
pub(super) async fn with_stub<T, F>(
    backend: ScalewayBackend,
    replies: Vec<Reply>,
    call: F,
) -> Result<(Result<T, ScalewayBackendError>, Vec<String>)>
where
    F: AsyncFnOnce(&ScalewayBackend) -> Result<T, ScalewayBackendError>,
{
    with_stub_style(backend, replies, BaseStyle::Plain, call).await
}

/// Runs `call` against a loopback API whose injected bases end in a slash.
///
/// This proves the URL helper joins a trailing-slash base and a leading-slash
/// suffix without producing `//`.
pub(super) async fn with_stub_trailing_slash<T, F>(
    backend: ScalewayBackend,
    replies: Vec<Reply>,
    call: F,
) -> Result<(Result<T, ScalewayBackendError>, Vec<String>)>
where
    F: AsyncFnOnce(&ScalewayBackend) -> Result<T, ScalewayBackendError>,
{
    with_stub_style(backend, replies, BaseStyle::TrailingSlash, call).await
}

/// Runs `call` against a loopback API with the chosen base style.
async fn with_stub_style<T, F>(
    mut backend: ScalewayBackend,
    replies: Vec<Reply>,
    style: BaseStyle,
    call: F,
) -> Result<(Result<T, ScalewayBackendError>, Vec<String>)>
where
    F: AsyncFnOnce(&ScalewayBackend) -> Result<T, ScalewayBackendError>,
{
    let stub = StubApi::start_with_style(replies, style).await?;
    backend.instance_api_base.clone_from(&stub.base_url);
    backend.block_api_base.clone_from(&stub.block_base_url);
    backend.iam_api_base.clone_from(&stub.iam_base_url);
    let result = tokio::time::timeout(Duration::from_secs(2), call(&backend))
        .await
        .context("lifecycle call exceeded its test bound")?;
    Ok((result, stub.finish().await?))
}
