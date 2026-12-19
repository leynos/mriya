//! Deadline-bounded polling for the live cache suite's volume deletion.
//!
//! Every lookup and pause is bounded by the time left until the delete
//! deadline, so a slow request cannot outlive the wait and turn a late 404
//! into success.

use anyhow::{Context, Result};
use mriya::{ScalewayBackendError, VolumeHandle};

use super::super::harness::{CacheHarness, DELETE_POLL, DELETE_WAIT};

/// Polls until the deleted volume is no longer found.
///
/// Every lookup and pause is bounded by the time left until the deadline, so a
/// slow request cannot outlive the wait and turn a late 404 into success.
pub(super) async fn wait_until_gone(harness: &CacheHarness, volume: &VolumeHandle) -> Result<bool> {
    let deadline = tokio::time::Instant::now() + DELETE_WAIT;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Ok(false);
        }
        let lookup = tokio::time::timeout(
            remaining,
            harness.backend.get_volume(&volume.zone, &volume.id),
        )
        .await;
        match lookup {
            Err(_) => return Ok(false),
            Ok(Err(ScalewayBackendError::VolumeNotInZone { .. })) => return Ok(true),
            Ok(Err(error)) => return Err(error).context("check deleted volume"),
            Ok(Ok(_)) => {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                if left.is_zero() {
                    return Ok(false);
                }
                tokio::time::sleep(DELETE_POLL.min(left)).await;
            }
        }
    }
}
