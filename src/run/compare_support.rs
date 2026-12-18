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
    /// Wrapper outcome authenticated from the result and its channel.
    pub(super) wrapper: crate::sync::WrapperOutcome,
}

/// Records one invocation's timing and outcome.
///
/// A wrapper stop or failure is recorded as a reason with no workload exit
/// code: the wrapper's own sentinel is not a status the workload reported.
pub(super) fn record_invocation(recorder: &mut RunRecorder<'_>, outcome: InvocationOutcome<'_>) {
    let (exit_code, error) = match outcome.result {
        Ok(output) => match outcome.wrapper {
            crate::sync::WrapperOutcome::WorkloadFinished => (output.exit_code, None),
            crate::sync::WrapperOutcome::DeadlineExceeded => {
                (None, Some(String::from("stopped at the declared lifetime")))
            }
            crate::sync::WrapperOutcome::WrapperFailed => (
                None,
                Some(String::from(crate::run::error::WRAPPER_FAILED_REASON)),
            ),
        },
        Err(err) => (None, Some(crate::run::error::sync_problem(err))),
    };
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

/// Classifies a remote result using the wrapper that produced it.
///
/// The syncer's wrapper, when one is configured, reports its outcome directly.
/// Otherwise the comparison built the wrapper, and its channel authenticates
/// both marker lines; a workload's own sentinel status is not trusted.
pub(super) fn authenticated_outcome(
    output: &crate::sync::RemoteCommandOutput,
    channel: &crate::sync::WrapperChannel,
) -> crate::sync::WrapperOutcome {
    if output.wrapper != crate::sync::WrapperOutcome::WorkloadFinished {
        return output.wrapper;
    }
    channel.classify(crate::sync::CommandResult {
        code: output.exit_code,
        stderr: &output.stderr,
    })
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
    clock: &dyn crate::provenance::Clock,
) -> PairedOutcome {
    let message = report.stop.message(report.stage);
    recorder.finish(
        crate::provenance::OutcomeRecord::new(report.stop.status(), Some(1), Some(message)),
        clock,
    );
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

/// Rejects an arm destination that overlaps the mounted cache volume.
///
/// An exact transfer deletes remote entries the arm does not contain, so an
/// arm directory inside the cache mount would prune the retained cache.
pub(super) fn validate_arm_destinations<E>(
    config: &crate::sync::SyncConfig,
    request: &InstanceRequest,
    arms: &[PairedArm],
) -> Result<(), RunError<E>>
where
    E: std::error::Error + 'static,
{
    if request.volume_id.is_none() {
        return Ok(());
    }
    let mount = camino::Utf8Path::new(&config.volume_mount_path);
    let remote = camino::Utf8Path::new(&config.remote_path);
    for arm in arms {
        let destination = remote.join(&arm.name);
        if paths_overlap(mount, &destination) {
            return Err(RunError::InvalidCompare {
                message: format!(
                    concat!(
                        "arm `{arm}` would transfer to {destination}, which overlaps the cache ",
                        "mount {mount}; choose a remote path outside the mount"
                    ),
                    arm = arm.name,
                    destination = destination,
                    mount = mount
                ),
            });
        }
    }
    Ok(())
}

/// Reports whether one path equals or contains the other.
fn paths_overlap(first: &camino::Utf8Path, second: &camino::Utf8Path) -> bool {
    first == second || first.starts_with(second) || second.starts_with(first)
}

/// Rejects a comparison whose syncer deadline outlives the invocation bound.
///
/// The syncer wraps every remote command with its own deadline; if that
/// deadline is later than the comparison's, the wrapper would let an
/// invocation run past the lifetime the comparison declared.
pub(super) fn validate_deadlines<E>(
    syncer_deadline: Option<Instant>,
    invocation_deadline: Option<Instant>,
) -> Result<(), RunError<E>>
where
    E: std::error::Error + 'static,
{
    if let (Some(syncer), Some(invocation)) = (syncer_deadline, invocation_deadline)
        && syncer > invocation
    {
        return Err(RunError::InvalidCompare {
            message: String::from(
                "the syncer command deadline is later than the comparison's declared lifetime",
            ),
        });
    }
    Ok(())
}

/// Converts the request's absolute expiry into a monotonic deadline.
///
/// # Errors
///
/// Returns the clock failure's text when the system clock predates the Unix
/// epoch. A caller must treat that as expired rather than as no bound.
pub(super) fn request_deadline(request: &InstanceRequest) -> Result<Option<Instant>, String> {
    let Some(expires_at) = request.expires_at_unix_seconds else {
        return Ok(None);
    };
    let expires = Duration::from_secs(expires_at);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|err| format!("the system clock is unavailable: {err}"))?;
    if expires <= now {
        // A declaration that is already past must read as expired, not be
        // rounded up into a fresh one-second budget.
        return Ok(Instant::now().checked_sub(Duration::from_secs(1)));
    }
    let remaining = expires
        .checked_sub(now)
        .ok_or_else(|| String::from("the declared lifetime cannot be represented as a duration"))?;
    Ok(Instant::now().checked_add(remaining))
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

#[cfg(test)]
mod tests {
    //! Destination-overlap rules for paired arms.

    use camino::Utf8Path;
    use rstest::rstest;

    use super::{authenticated_outcome, paths_overlap};
    use crate::sync::{RemoteCommandOutput, WrapperChannel, WrapperOutcome};

    /// Builds a remote result and the channel that produced it.
    fn classify(code: Option<i32>, stderr: &str, wrapper: WrapperOutcome) -> WrapperOutcome {
        let output = RemoteCommandOutput {
            exit_code: code,
            stdout: String::new(),
            stderr: stderr.to_owned(),
            wrapper,
        };
        let channel = WrapperChannel {
            command: String::new(),
            deadline_marker: String::from("deadline-nonce"),
            failure_marker: String::from("failure-nonce"),
        };
        authenticated_outcome(&output, &channel)
    }

    #[rstest]
    #[case::deadline_marker(
        Some(251),
        "deadline-nonce",
        WrapperOutcome::WorkloadFinished,
        WrapperOutcome::DeadlineExceeded
    )]
    #[case::failure_marker(
        Some(252),
        "failure-nonce",
        WrapperOutcome::WorkloadFinished,
        WrapperOutcome::WrapperFailed
    )]
    #[case::workload_sentinel_without_marker(
        Some(251),
        "",
        WrapperOutcome::WorkloadFinished,
        WrapperOutcome::WorkloadFinished
    )]
    #[case::syncer_wrapper_wins(
        Some(251),
        "",
        WrapperOutcome::DeadlineExceeded,
        WrapperOutcome::DeadlineExceeded
    )]
    fn classification_uses_the_authenticated_wrapper(
        #[case] code: Option<i32>,
        #[case] stderr: &str,
        #[case] wrapper: WrapperOutcome,
        #[case] expected: WrapperOutcome,
    ) {
        assert_eq!(classify(code, stderr, wrapper), expected);
    }

    #[rstest]
    #[case::same("/mriya", "/mriya", true)]
    #[case::arm_below_mount("/mriya", "/mriya/cargo", true)]
    #[case::mount_below_arm("/mriya/cargo", "/mriya", true)]
    #[case::sibling("/mriya", "/work", false)]
    #[case::shared_prefix("/mriya", "/mriya-other", false)]
    fn overlap_is_component_wise(
        #[case] first: &str,
        #[case] second: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(
            paths_overlap(Utf8Path::new(first), Utf8Path::new(second)),
            expected
        );
    }
}
