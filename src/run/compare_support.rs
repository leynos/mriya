//! Helpers shared by the paired-comparison orchestration.
//!
//! The ordering and schedule live in their own modules; these are the small
//! pure or recording helpers the orchestration calls.

use std::{
    io::Write as _,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use super::{PairedArm, PairedOutcome, RunError, RunRecorder, RunStop, ScheduledInvocation};
use crate::backend::{InstanceHandle, InstanceNetworking, InstanceRequest};

/// The inputs one paired comparison runs.
#[derive(Clone, Copy, Debug)]
pub struct PairedRequest<'a> {
    /// The instance request to submit.
    pub request: &'a InstanceRequest,
    /// The two staged arms, in declaration order.
    pub arms: &'a [PairedArm],
    /// The command each invocation runs.
    pub remote_command: &'a str,
    /// Number of alternating pairs.
    pub pairs: u32,
}

/// The created instance and arm set one invocation or transfer acts on.
#[derive(Clone, Copy, Debug)]
pub(super) struct PairedResources<'a> {
    /// The created instance.
    pub(super) handle: &'a InstanceHandle,
    /// How to reach it.
    pub(super) networking: &'a InstanceNetworking,
    /// The staged arms.
    pub(super) arms: &'a [PairedArm],
}

/// One scheduled invocation and the resources it uses.
#[derive(Clone, Copy, Debug)]
pub(super) struct PairedInvocation<'a> {
    /// The instance and arm set.
    pub(super) resources: PairedResources<'a>,
    /// The command each invocation runs.
    pub(super) remote_command: &'a str,
    /// Which round, position and arm this invocation is.
    pub(super) scheduled: ScheduledInvocation,
}

/// A stop and the lifecycle stage it interrupted.
#[derive(Clone, Copy, Debug)]
pub(super) struct StopReport<'a> {
    /// Why the run stopped.
    pub(super) stop: RunStop,
    /// Which step was stopped.
    pub(super) stage: &'a str,
}

/// Records a stop before any instance exists.
pub(super) fn record_stop_without_instance(
    recorder: &mut RunRecorder<'_>,
    report: StopReport<'_>,
) -> PairedOutcome {
    let message = report.stop.message(report.stage);
    recorder.finish(report.stop.status(), Some(1), Some(message));
    PairedOutcome { exit_code: 1 }
}

/// Rejects a comparison that does not have exactly two distinct named arms.
pub(super) fn validate_arms<E>(arms: &[PairedArm]) -> Result<(), RunError<E>>
where
    E: std::error::Error + 'static,
{
    if arms.len() != 2 {
        return Err(RunError::InvalidCompare {
            message: format!("exactly two arms are required, got {}", arms.len()),
        });
    }
    let first = arms.first().map(|arm| arm.name.as_str());
    let second = arms.get(1).map(|arm| arm.name.as_str());
    if first == second {
        return Err(RunError::InvalidCompare {
            message: format!(
                "arm names must be unique, got `{}` twice",
                first.unwrap_or_default()
            ),
        });
    }
    Ok(())
}

/// Converts the request's absolute expiry into a monotonic deadline.
pub(super) fn request_deadline(request: &InstanceRequest) -> Option<Instant> {
    let expires = request.expires_at_unix_seconds?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    if expires <= now {
        // A declaration that is already past must read as expired, not be
        // rounded up into a fresh one-second budget.
        return Instant::now().checked_sub(Duration::from_secs(1));
    }
    Instant::now().checked_add(Duration::from_secs(expires - now))
}

/// Prints an attributable header for one invocation.
pub(super) fn announce(invocation: ScheduledInvocation, arm: &str) {
    let mut stderr = std::io::stderr();
    writeln!(
        stderr,
        "[mriya compare] round {} position {} arm {arm}",
        invocation.round, invocation.position
    )
    .ok();
}
