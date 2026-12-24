//! Block Storage volume lookup, readiness polling and deletion.
//!
//! These helpers own the `/block/v1/zones/{zone}/volumes` contract. A lookup
//! that returns 404 is reported as [`ScalewayBackendError::VolumeNotInZone`]
//! because the caller supplies the zone and the usual cause is a volume in a
//! different Availability Zone. Deletion treats 404 as success so a retried
//! teardown is idempotent.

use std::{future::Future, sync::Arc, time::Duration};

use serde::Deserialize;
use tokio::time::{Instant, sleep, timeout};

use super::super::{ScalewayBackend, ScalewayBackendError, types::SbsVolume};
use crate::{
    provisioning::{ProvisioningReporter, VolumeStatusPoll},
    volume::{VolumeHandle, VolumeState, VolumeStatus},
};

/// Response wrapper for a Block Storage volume listing.
#[derive(Deserialize)]
struct VolumeListResponse {
    /// Volumes returned by the listing; absent in an incomplete response.
    volumes: Option<Vec<SbsVolume>>,
}

impl ScalewayBackend {
    /// Lists the volumes in `zone` that carry `tag`.
    ///
    /// Used to reconcile a create request whose response was lost: the tag is
    /// unique to one attempt, so a match can only be a volume that request
    /// created.
    ///
    /// # Errors
    ///
    /// Returns a provider error when the listing is rejected or its body
    /// cannot be parsed.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let volumes = backend.list_volumes_with_tag("fr-par-1", "mriya-init-abc").await?;
    /// assert!(volumes.is_empty() || volumes.len() == 1);
    /// ```
    pub(in crate::scaleway) async fn list_volumes_with_tag(
        &self,
        zone: &str,
        tag: &str,
    ) -> Result<Vec<SbsVolume>, ScalewayBackendError> {
        let url = format!("{}/zones/{zone}/volumes", self.block_api_base);
        let response = super::http::send_raw(
            super::HTTP_CLIENT
                .get(&url)
                .query(&[("tags", tag), ("include_deleted", "false")])
                .header("X-Auth-Token", &self.config.secret_key),
        )
        .await?;
        let checked = response
            .error_for_status()
            .map_err(|err| super::http::request_error(&err))?;
        let listing: VolumeListResponse =
            checked
                .json()
                .await
                .map_err(|err| ScalewayBackendError::Provider {
                    message: err.to_string(),
                })?;
        // A missing field is not an empty listing: treating it as one would
        // let reconciliation claim that no volume exists.
        listing
            .volumes
            .ok_or_else(|| ScalewayBackendError::Provider {
                message: String::from("volume listing has no volumes field"),
            })
    }
    /// Reads one Block Storage volume from `zone`.
    ///
    /// # Parameters
    ///
    /// - `zone`: Availability Zone whose Block Storage endpoint is queried.
    /// - `volume_id`: provider identifier of the volume to read.
    ///
    /// # Returns
    ///
    /// The volume's current [`VolumeState`], including its provider status.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::VolumeNotInZone`] for a 404, a provider
    /// error for any other rejected response, and
    /// [`ScalewayBackendError::Provider`] when the success body cannot be
    /// parsed.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let state = backend.get_volume("fr-par-1", "11111111-1111-1111-1111-111111111111").await?;
    /// assert_eq!(state.status, VolumeStatus::Available);
    /// ```
    pub async fn get_volume(
        &self,
        zone: &str,
        volume_id: &str,
    ) -> Result<VolumeState, ScalewayBackendError> {
        let url = format!("{}/zones/{zone}/volumes/{volume_id}", self.block_api_base);
        let response = super::http::send_raw(
            super::HTTP_CLIENT
                .get(&url)
                .header("X-Auth-Token", &self.config.secret_key),
        )
        .await?;

        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(ScalewayBackendError::VolumeNotInZone {
                volume_id: volume_id.to_owned(),
                zone: zone.to_owned(),
            });
        }
        if status.is_client_error() {
            return Err(super::http::api_error(response).await);
        }
        let checked = response
            .error_for_status()
            .map_err(|err| super::http::request_error(&err))?;
        let volume: SbsVolume =
            checked
                .json()
                .await
                .map_err(|err| ScalewayBackendError::Provider {
                    message: err.to_string(),
                })?;
        Ok(volume.into_state())
    }

    /// Polls until the volume reports `expected`, returning its final state.
    ///
    /// The backend's polling interval and wait timeout apply, matching the
    /// instance readiness waits. An `error` or `deleted` status fails
    /// immediately rather than waiting for the deadline.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::VolumeUnavailable`] for a terminal
    /// provider failure, [`ScalewayBackendError::VolumeStatusTimeout`] when the
    /// deadline elapses, and any lookup error from
    /// [`ScalewayBackend::get_volume`].
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // Creation reports `creating` before the volume accepts an attachment.
    /// let state = backend
    ///     .wait_for_volume_status("fr-par-1", &handle.id, VolumeStatus::Available)
    ///     .await?;
    /// assert_eq!(state.status, VolumeStatus::Available);
    /// ```
    pub(in crate::scaleway) async fn wait_for_volume_status(
        &self,
        zone: &str,
        volume_id: &str,
        expected: VolumeStatus,
    ) -> Result<VolumeState, ScalewayBackendError> {
        poll_for_volume_status(
            volume_id,
            &expected,
            VolumePollSettings {
                poll_interval: self.poll_interval,
                wait_timeout: self.wait_timeout,
                reporter: self.reporter.clone(),
            },
            || self.get_volume(zone, volume_id),
        )
        .await
    }

    /// Deletes a volume that the current operation owns.
    ///
    /// # Errors
    ///
    /// Returns [`ScalewayBackendError::VolumeDeleteFailed`] for a rejected
    /// deletion. A 404 is treated as success because the volume is already
    /// gone, which makes a retried teardown idempotent.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A successful or already-deleted volume both resolve to `Ok`.
    /// backend.delete_volume(&handle).await?;
    /// ```
    pub(in crate::scaleway) async fn delete_volume(
        &self,
        handle: &VolumeHandle,
    ) -> Result<(), ScalewayBackendError> {
        let url = format!(
            "{}/zones/{}/volumes/{}",
            self.block_api_base, handle.zone, handle.id
        );
        let response = super::http::send_raw(
            super::HTTP_CLIENT
                .delete(&url)
                .header("X-Auth-Token", &self.config.secret_key),
        )
        .await?;

        let status = response.status();
        if status.is_success() || status == reqwest::StatusCode::NOT_FOUND {
            return Ok(());
        }

        // The status separates a permissions refusal from a conflict, and a
        // body that cannot be read must not silently become an empty message.
        let message = match response.text().await {
            Ok(body) => format!("volume deletion returned {status}: {body}"),
            Err(error) => format!("volume deletion returned {status}; body unreadable: {error}"),
        };
        Err(ScalewayBackendError::VolumeDeleteFailed {
            volume_id: handle.id.clone(),
            message,
        })
    }
}

/// Timing controls and diagnostics for the volume status poll.
#[derive(Clone, Debug)]
pub(super) struct VolumePollSettings {
    /// Delay between provider reads.
    pub(super) poll_interval: Duration,
    /// Total time allowed before a timeout.
    pub(super) wait_timeout: Duration,
    /// Optional reporter that receives each completed status read.
    pub(super) reporter: Option<Arc<dyn ProvisioningReporter>>,
}

/// Builds the error for a status that can never become `available`.
fn terminal_volume_error(volume_id: &str, status: &VolumeStatus) -> Option<ScalewayBackendError> {
    let guidance = match status {
        VolumeStatus::Deleted => "create a replacement volume; this one cannot become available",
        VolumeStatus::Error => "inspect the provider failure before retrying",
        _ => return None,
    };
    Some(ScalewayBackendError::VolumeUnavailable {
        volume_id: volume_id.to_owned(),
        status: status.to_string(),
        guidance: String::from(guidance),
    })
}

/// Reads one volume state within `deadline`, returning `None` when the budget
/// is exhausted.
///
/// Tokio polls the read before its timer, so a read that becomes ready at the
/// same instant as the deadline can still return `Ok`. Checking the clock
/// after the read rejects that late observation without discarding the
/// previously observed status used in the timeout diagnostic.
async fn bounded_volume_fetch<F, Fut>(
    deadline: Instant,
    fetch: &mut F,
) -> Result<Option<VolumeState>, ScalewayBackendError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<VolumeState, ScalewayBackendError>>,
{
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Ok(None);
    }
    let state = match timeout(remaining, fetch()).await {
        Ok(result) => result?,
        Err(_elapsed) => return Ok(None),
    };
    Ok((Instant::now() < deadline).then_some(state))
}

/// Pauses between polls without exceeding `deadline`, reporting whether any
/// budget remains for another read.
async fn pause_before_next_poll(deadline: Instant, poll_interval: Duration) -> bool {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return false;
    }
    sleep(poll_interval.min(left)).await;
    true
}

/// Polls `fetch` until the volume reports `expected` or a terminal state.
///
/// Keeping the loop separate from the HTTP call lets unit tests drive the
/// production algorithm with scripted states, including the timeout path,
/// without scripting an unbounded number of responses.
///
/// # Errors
///
/// Returns [`ScalewayBackendError::VolumeUnavailable`] for `error` or
/// `deleted`, [`ScalewayBackendError::VolumeStatusTimeout`] when the deadline
/// elapses, and any error returned by `fetch`. Each read is bounded by the
/// remaining wait budget, so a read cannot start before the deadline and be
/// accepted after it. A read that finishes within the budget with the expected
/// status is still successful, and the timeout error names the last status
/// observed before the budget ran out.
pub(super) async fn poll_for_volume_status<F, Fut>(
    volume_id: &str,
    expected: &VolumeStatus,
    settings: VolumePollSettings,
    mut fetch: F,
) -> Result<VolumeState, ScalewayBackendError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<VolumeState, ScalewayBackendError>>,
{
    let started = Instant::now();
    let deadline = started + settings.wait_timeout;
    let expected_text = expected.to_string();
    let mut last_status = String::from("unknown");
    let mut previous_observed: Option<String> = None;
    let mut attempt: u32 = 0;

    loop {
        let Some(state) = bounded_volume_fetch(deadline, &mut fetch).await? else {
            break;
        };
        attempt = attempt.saturating_add(1);
        let observed = state.status.to_string();
        let is_transition = previous_observed.as_deref() != Some(observed.as_str());
        if let Some(reporter) = settings.reporter.as_deref() {
            reporter.volume_status_polled(&VolumeStatusPoll {
                volume_id: volume_id.to_owned(),
                expected: expected_text.clone(),
                observed: observed.clone(),
                attempt,
                elapsed: started.elapsed(),
                is_transition,
            });
        }
        previous_observed = Some(observed);
        if state.status == *expected {
            return Ok(state);
        }
        if let Some(error) = terminal_volume_error(volume_id, &state.status) {
            return Err(error);
        }

        last_status = state.status.to_string();
        if !pause_before_next_poll(deadline, settings.poll_interval).await {
            break;
        }
    }

    Err(ScalewayBackendError::VolumeStatusTimeout {
        volume_id: volume_id.to_owned(),
        expected: expected.to_string(),
        last_status,
    })
}
