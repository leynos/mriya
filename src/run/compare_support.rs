//! Helpers shared by the paired-comparison orchestration.
//!
//! The ordering and schedule live in their own modules; these are the small
//! pure or recording helpers the orchestration calls.

use std::{io::Write as _, time::Instant};

use super::{
    PairedArm,
    PairedOutcome,
    RunError,
    RunOrchestrator,
    RunRecorder,
    RunStop,
    ScheduledInvocation,
    deadline::{RequestDeadlineError, request_deadline},
};
use crate::{
    backend::{Backend, InstanceHandle, InstanceNetworking, InstanceRequest},
    provenance::InvocationRecord,
    sync::CommandRunner,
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
    /// The effective comparison deadline resolved once at the start.
    pub(super) deadline: Option<Instant>,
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
pub(super) fn validate_arms<E>(arm_names: &[&str], pairs: u32) -> Result<(), RunError<E>>
where
    E: std::error::Error + 'static,
{
    if pairs < 5 {
        return Err(RunError::InvalidCompare {
            message: format!("at least five alternating pairs are required, got {pairs}"),
        });
    }
    if arm_names.len() != 2 {
        return Err(RunError::InvalidCompare {
            message: format!("exactly two arms are required, got {}", arm_names.len()),
        });
    }
    for name in arm_names {
        if !is_safe_arm_name(name) {
            return Err(RunError::InvalidCompare {
                message: format!(
                    "arm name `{name}` must contain only ASCII letters, digits, '-' or '_'"
                ),
            });
        }
    }
    if arm_names.first() == arm_names.get(1) {
        return Err(RunError::InvalidCompare {
            message: format!(
                "arm names must be unique, got `{}` twice",
                arm_names.first().copied().unwrap_or_default()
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

/// The destination paths an arm transfer must avoid.
#[derive(Clone, Copy, Debug)]
pub(super) struct ArmDestinations<'a> {
    /// Remote path each arm directory sits under.
    pub(super) remote_path: &'a camino::Utf8Path,
    /// Mounted cache path the arm directories must not overlap.
    pub(super) cache_mount: &'a camino::Utf8Path,
}

/// Rejects an arm destination that overlaps the mounted cache volume.
///
/// An exact transfer deletes remote entries the arm does not contain, so an
/// arm directory inside the cache mount would prune the retained cache. Paths
/// are normalized before comparison, so `..` components cannot disguise an
/// overlap; the guest-side resolution happens later, before the mount.
pub(super) fn validate_arm_destinations<E>(
    destinations: ArmDestinations<'_>,
    request: &InstanceRequest,
    arm_names: &[&str],
) -> Result<(), RunError<E>>
where
    E: std::error::Error + 'static,
{
    if request.volume_id.is_none() {
        return Ok(());
    }
    let ArmDestinations {
        remote_path,
        cache_mount,
    } = destinations;
    for arm in arm_names {
        let destination = remote_path.join(arm);
        if crate::sync::paths_overlap(cache_mount, &destination) {
            return Err(RunError::InvalidDestination {
                message: format!(
                    concat!(
                        "arm `{arm}` would transfer to {destination}, which overlaps the cache ",
                        "mount {mount}; choose a remote path outside the mount"
                    ),
                    arm = arm,
                    destination = destination,
                    mount = cache_mount
                ),
            });
        }
    }
    Ok(())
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
    match (syncer_deadline, invocation_deadline) {
        (None, Some(_)) => Err(RunError::InvalidCompare {
            message: String::from(
                "the comparison has a declared lifetime but the syncer has no command deadline",
            ),
        }),
        (Some(syncer), Some(invocation)) if syncer > invocation => Err(RunError::InvalidCompare {
            message: String::from(
                "the syncer command deadline is later than the comparison's declared lifetime",
            ),
        }),
        _ => Ok(()),
    }
}

/// Rejects a bounded comparison whose command runner ignores deadlines.
///
/// A comparison with a declared lifetime must stop its arm transfers at that
/// lifetime. A runner whose bounded methods ignore the deadline cannot honour
/// that guarantee, so the comparison is refused before any instance exists.
pub(super) fn validate_deadline_capability<E>(
    supports_deadlines: bool,
    comparison_deadline: Option<Instant>,
) -> Result<(), RunError<E>>
where
    E: std::error::Error + 'static,
{
    if comparison_deadline.is_some() && !supports_deadlines {
        return Err(RunError::InvalidCompare {
            message: String::from(
                "the comparison has a declared lifetime but the configured command runner ignores deadlines",
            ),
        });
    }
    Ok(())
}

pub(super) use super::deadline::earliest_deadline;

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

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + crate::volume::VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Returns the request expiry resolved for this comparison.
    ///
    /// A caller that resolved the expiry once, such as the CLI before it built
    /// the syncer, supplies it through `with_request_deadline`; otherwise the
    /// expiry is resolved once here from the orchestrator's clock. Reusing one
    /// `Instant` keeps the syncer, validation, readiness, preparation, schedule
    /// and stop checks on the same bound even if the wall-clock second changes
    /// between steps.
    pub(super) fn resolve_request_deadline(
        &self,
        request: &InstanceRequest,
    ) -> Result<Option<Instant>, RequestDeadlineError> {
        match self.resolved_request_deadline {
            super::SuppliedRequestDeadline::ResolvedNone => Ok(None),
            super::SuppliedRequestDeadline::Resolved(deadline) => Ok(Some(deadline)),
            super::SuppliedRequestDeadline::Unresolved => {
                request_deadline(request, self.clock.as_ref())
            }
        }
    }

    /// Resolves the comparison request deadline, finishing the record when it
    /// cannot be resolved.
    ///
    /// A clock or deadline failure is not an expiry: the comparison still
    /// fails closed before provisioning, but the operator and the manifest can
    /// tell a broken clock from a declared bound.
    pub(super) fn resolve_paired_deadline(
        &self,
        request: &InstanceRequest,
        recorder: &mut RunRecorder<'_>,
    ) -> Result<Option<Instant>, RunError<B::Error>> {
        self.resolve_request_deadline(request).map_err(|err| {
            let error = RunError::DeadlineUnresolved {
                message: err.to_string(),
            };
            recorder.finish(
                crate::provenance::OutcomeRecord::new(
                    error.status(),
                    None,
                    Some(error.manifest_message()),
                ),
                self.clock.as_ref(),
            );
            error
        })
    }

    /// Returns why the comparison should stop now, if it should.
    ///
    /// The gate owns cancellation and its configured deadline; `deadline` is
    /// the earlier of that gate deadline and the request expiry resolved for
    /// this comparison. Cancellation is reported before expiry so an operator's
    /// interrupt is not hidden by a near-simultaneous lifetime.
    pub(super) fn stop_now(&self, deadline: Option<Instant>) -> Option<RunStop> {
        if let Some(stop) = self.gate.stop() {
            return Some(stop);
        }
        deadline
            .filter(|limit| self.gate.now() >= *limit)
            .map(|_| RunStop::Expired)
    }
}

#[cfg(test)]
#[path = "compare_support_tests.rs"]
mod tests;
