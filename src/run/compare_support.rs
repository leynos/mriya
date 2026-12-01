//! Helpers shared by the paired-comparison orchestration.
//!
//! The ordering and schedule live in their own modules; these are the small
//! pure or recording helpers the orchestration calls.

use std::{
    io::Write as _,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use super::{PairedArm, PairedOutcome, RunError, RunRecorder, RunStop, ScheduledInvocation};
use crate::{
    backend::{InstanceHandle, InstanceNetworking, InstanceRequest},
    provenance::InvocationRecord,
};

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
    /// The request whose lifetime bounds the comparison.
    pub(super) request: &'a InstanceRequest,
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
    /// Absolute time the invocation must finish by, when one is declared.
    pub(super) deadline: Option<Instant>,
}

/// The timing and result of one scheduled invocation.
#[derive(Clone, Copy)]
pub(super) struct InvocationOutcome<'a> {
    /// The arm that ran.
    pub(super) arm: &'a PairedArm,
    /// Which round, position and arm this invocation is.
    pub(super) scheduled: ScheduledInvocation,
    /// RFC 3339 timestamp when the invocation started.
    pub(super) started_at: &'a str,
    /// RFC 3339 timestamp when the invocation finished.
    pub(super) finished_at: &'a str,
    /// The invocation's result.
    pub(super) result: &'a Result<crate::sync::RemoteCommandOutput, crate::sync::SyncError>,
}

/// Records one invocation's timing and outcome.
pub(super) fn record_invocation(recorder: &mut RunRecorder<'_>, outcome: InvocationOutcome<'_>) {
    let exit_code = outcome
        .result
        .as_ref()
        .ok()
        .and_then(|output| output.exit_code);
    let error = outcome
        .result
        .as_ref()
        .err()
        .map(crate::run::error::sync_problem);
    recorder.record_invocation(InvocationRecord {
        arm: Some(outcome.arm.name.clone()),
        round: Some(outcome.scheduled.round),
        position: Some(outcome.scheduled.position),
        command: recorder.command().to_vec(),
        started_at: outcome.started_at.to_owned(),
        finished_at: outcome.finished_at.to_owned(),
        exit_code,
        error,
    });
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
pub(super) fn validate_arms<E>(arms: &[PairedArm], pairs: u32) -> Result<(), RunError<E>>
where
    E: std::error::Error + 'static,
{
    if pairs < 5 {
        return Err(RunError::InvalidCompare {
            message: format!("at least five alternating pairs are required, got {pairs}"),
        });
    }
    if arms.len() != 2 {
        return Err(RunError::InvalidCompare {
            message: format!("exactly two arms are required, got {}", arms.len()),
        });
    }
    let mut names = Vec::with_capacity(2);
    for arm in arms {
        if !is_safe_arm_name(&arm.name) {
            return Err(RunError::InvalidCompare {
                message: format!(
                    "arm name `{}` must contain only ASCII letters, digits, '-' or '_'",
                    arm.name
                ),
            });
        }
        names.push(arm.name.as_str());
    }
    if names.first() == names.get(1) {
        return Err(RunError::InvalidCompare {
            message: format!(
                "arm names must be unique, got `{}` twice",
                names.first().copied().unwrap_or_default()
            ),
        });
    }
    Ok(())
}

/// Reports whether an arm name maps to one distinct remote directory.
fn is_safe_arm_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
}

/// Converts the request's absolute expiry into a monotonic deadline.
pub(super) fn request_deadline(request: &InstanceRequest) -> Option<Instant> {
    let expires = Duration::from_secs(request.expires_at_unix_seconds?);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    if expires <= now {
        // A declaration that is already past must read as expired, not be
        // rounded up into a fresh one-second budget.
        return Instant::now().checked_sub(Duration::from_secs(1));
    }
    let remaining = expires.checked_sub(now)?;
    Instant::now().checked_add(remaining)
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
