//! Reconciliation of ambiguous create requests by allocation tag.
//!
//! A create whose response never arrived may still have been applied. The tag
//! written to the request before it was sent is the only durable correlation,
//! so reconciliation lists by tag, verifies the tag and scope locally, and
//! treats two different matches as ambiguous rather than guessing.

use tokio::time::sleep;

use super::{
    api::ListQuery,
    deadline::{deadline_after, has_expired, pause_before},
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
        let deadline = deadline_after(self.wait_timeout);
        loop {
            // Never start a listing once the window has closed. A listing is
            // bounded by the remaining deadline, so a late match is unresolved.
            if has_expired(deadline) {
                return Ok(None);
            }
            let Some(matches) = self
                .list_servers_before(
                    ListQuery {
                        zone: &scope.zone,
                        project_id: &scope.project_id,
                        tag: Some(tag.as_str()),
                    },
                    deadline,
                )
                .await?
            else {
                return Ok(None);
            };
            match matches.as_slice() {
                [] => {}
                [server] => {
                    self.record_resource("instance", &server.id);
                    return Ok(Some(server.clone()));
                }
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

            let Some(delay) = pause_before(deadline, self.poll_interval) else {
                return Ok(None);
            };
            if self.work_stopped_reason().is_some() {
                return Ok(None);
            }
            sleep(delay).await;
        }
    }

    /// Finds a server carrying the production run identity with one listing.
    ///
    /// A cancelled create that is reconciled by the exact run tag uses one
    /// listing: retrying the create would risk a duplicate billable server.
    pub(in crate::scaleway) async fn find_server_by_identity(
        &self,
        identity: &crate::scaleway::RunIdentity,
        scope: &AllocationScope,
    ) -> Result<Option<ServerModel>, ScalewayBackendError> {
        let matches = self
            .list_servers(ListQuery {
                zone: &scope.zone,
                project_id: &scope.project_id,
                tag: Some(identity.run_tag()),
            })
            .await?;
        let mut matching = matches
            .into_iter()
            .filter(|server| server.has_tag(identity.run_tag()));
        let Some(first) = matching.next() else {
            return Ok(None);
        };
        if matching.next().is_some() {
            return Err(ScalewayBackendError::AmbiguousOutcome {
                operation: String::from("reconcile server by run tag"),
                message: format!(
                    "more than one server carries run tag {} in zone {}",
                    identity.run_tag(),
                    scope.zone
                ),
            });
        }
        self.record_resource("instance", &first.id);
        Ok(Some(first))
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
        let deadline = deadline_after(self.wait_timeout);
        loop {
            // Never start a listing once the window has closed. A listing is
            // bounded by the remaining deadline, so a late match is unresolved.
            if has_expired(deadline) {
                return Ok(None);
            }
            let Some(matches) = self
                .list_instance_volumes_before(
                    ListQuery {
                        zone: &scope.zone,
                        project_id: &scope.project_id,
                        tag: Some(tag.as_str()),
                    },
                    deadline,
                )
                .await?
            else {
                return Ok(None);
            };
            match matches.as_slice() {
                [] => {}
                [volume] => {
                    self.record_resource("volume", &volume.id);
                    return Ok(Some(volume.clone()));
                }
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

            let Some(delay) = pause_before(deadline, self.poll_interval) else {
                return Ok(None);
            };
            sleep(delay).await;
        }
    }
}
