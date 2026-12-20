//! Reconciliation of ambiguous create requests by allocation tag.
//!
//! A create whose response never arrived may still have been applied. The tag
//! written to the request before it was sent is the only durable correlation,
//! so reconciliation lists by tag, verifies the tag and scope locally, and
//! treats two different matches as ambiguous rather than guessing.

use std::{future::Future, time::Duration};

use tokio::time::{Instant, sleep, timeout_at};

use super::{
    api::ListQuery,
    models::{ServerModel, VolumeModel},
};
use crate::{
    ownership::{AllocationScope, AllocationTag},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

impl ScalewayBackend {
    /// Finds a server carrying `tag` with a single listing.
    ///
    /// Cleanup uses this to discover an allocation whose create response was
    /// lost. One successful listing is authoritative at that point: the create
    /// either completed or it did not, and a journal whose outcome is still
    /// unknown is kept for `mriya recover` rather than polled here.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::AmbiguousOutcome`] when more than one
    /// server carries the tag, and any listing failure.
    pub(in crate::scaleway) async fn find_server_by_tag(
        &self,
        tag: &AllocationTag,
        scope: &AllocationScope,
    ) -> Result<Option<ServerModel>, ScalewayBackendError> {
        let matches = self
            .list_servers(ListQuery {
                zone: &scope.zone,
                project_id: &scope.project_id,
                tag: Some(tag.as_str()),
            })
            .await?;
        match matches.as_slice() {
            [] => Ok(None),
            [server] => Ok(Some(server.clone())),
            several => Err(ScalewayBackendError::AmbiguousOutcome {
                operation: String::from("reconcile server"),
                message: format!(
                    "{} servers carry allocation tag {tag} in zone {}",
                    several.len(),
                    scope.zone
                ),
            }),
        }
    }

    /// Polls for a server carrying `tag` within the backend's wait window.
    ///
    /// Returns `Ok(None)` when the window closes with no match, which the
    /// caller reports as an unknown allocation outcome rather than an absence.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::AmbiguousOutcome`] when more than one
    /// server carries the tag, and any listing failure.
    pub(in crate::scaleway) async fn reconcile_server(
        &self,
        tag: &AllocationTag,
        scope: &AllocationScope,
    ) -> Result<Option<ServerModel>, ScalewayBackendError> {
        let deadline = Instant::now() + self.wait_timeout;
        loop {
            // Never start a listing once the window has closed. A listing is
            // bounded by the remaining deadline, so a late match is unresolved.
            if Instant::now() >= deadline {
                return Ok(None);
            }
            let listing = self.list_servers(ListQuery {
                zone: &scope.zone,
                project_id: &scope.project_id,
                tag: Some(tag.as_str()),
            });
            let Some(matches) = list_before_deadline(deadline, listing).await? else {
                return Ok(None);
            };
            match matches.as_slice() {
                [] => {}
                [server] => return Ok(Some(server.clone())),
                several => {
                    return Err(ScalewayBackendError::AmbiguousOutcome {
                        operation: String::from("reconcile server"),
                        message: format!(
                            "{} servers carry allocation tag {tag} in zone {}",
                            several.len(),
                            scope.zone
                        ),
                    });
                }
            }

            let Some(delay) = next_poll_delay(deadline, self.poll_interval) else {
                return Ok(None);
            };
            sleep(delay).await;
        }
    }

    /// Polls for a volume carrying `tag` within the backend's wait window.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::AmbiguousOutcome`] when more than one
    /// volume carries the tag, and any listing failure.
    pub(in crate::scaleway) async fn reconcile_volume(
        &self,
        tag: &AllocationTag,
        scope: &AllocationScope,
    ) -> Result<Option<VolumeModel>, ScalewayBackendError> {
        let deadline = Instant::now() + self.wait_timeout;
        loop {
            // Never start a listing once the window has closed. A listing is
            // bounded by the remaining deadline, so a late match is unresolved.
            if Instant::now() >= deadline {
                return Ok(None);
            }
            let listing = self.list_instance_volumes(ListQuery {
                zone: &scope.zone,
                project_id: &scope.project_id,
                tag: Some(tag.as_str()),
            });
            let Some(matches) = list_before_deadline(deadline, listing).await? else {
                return Ok(None);
            };
            match matches.as_slice() {
                [] => {}
                [volume] => return Ok(Some(volume.clone())),
                several => {
                    return Err(ScalewayBackendError::AmbiguousOutcome {
                        operation: String::from("reconcile volume"),
                        message: format!(
                            "{} volumes carry allocation tag {tag} in zone {}",
                            several.len(),
                            scope.zone
                        ),
                    });
                }
            }

            let Some(delay) = next_poll_delay(deadline, self.poll_interval) else {
                return Ok(None);
            };
            sleep(delay).await;
        }
    }
}

/// Runs a full paginated listing under the reconciliation deadline.
///
/// The deadline covers every page and, for volumes, both provider volume
/// types. Expiry returns `Ok(None)`, which the caller treats as an unresolved
/// allocation rather than a late match.
async fn list_before_deadline<T, F>(
    deadline: Instant,
    listing: F,
) -> Result<Option<Vec<T>>, ScalewayBackendError>
where
    F: Future<Output = Result<Vec<T>, ScalewayBackendError>>,
{
    timeout_at(deadline, listing)
        .await
        .map_or_else(|_| Ok(None), |result| result.map(Some))
}

/// Returns how long to wait before the next poll.
///
/// The sleep never extends past the reconciliation window: once it closes,
/// `None` tells the caller to return an unresolved outcome instead of trying
/// another listing.
fn next_poll_delay(deadline: Instant, poll_interval: Duration) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    (!remaining.is_zero()).then_some(remaining.min(poll_interval))
}
