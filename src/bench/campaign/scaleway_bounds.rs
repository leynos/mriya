//! Bounding an attempt's work and teardown, and preserving what survived.
//!
//! The workload and the teardown have separate deadlines. When teardown fails
//! after the workload completed, the measurements are still real, so the
//! failure carries them as a partial record rather than discarding paid work.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use camino::Utf8PathBuf;

use super::{
    PlannedAttempt,
    ports::AttemptFailure,
    scaleway_driver::ScalewayDriver,
    scaleway_facts::elapsed_nanos,
};
use crate::{
    ObservedRun,
    RunOrchestrator,
    ScalewayBackend,
    backend::InstanceRequest,
    bench::{lifecycle::RecordingSink, observe::RecordingObserver, record::TreePin},
    sync::DeadlineCommandRunner,
};

/// Extra time allowed for teardown after an attempt's declared lifetime.
const TEARDOWN_GRACE: Duration = Duration::from_secs(300);

/// How a bounded attempt ended when it did not return an observed run.
pub(super) enum BoundedOutcome {
    /// The attempt returned an error before the workload completed.
    Failed(String),
    /// The workload completed but its teardown did not.
    ///
    /// The observations are preserved because the work was already paid for,
    /// even though the attempt cannot become a complete run record.
    TeardownFailed {
        /// Why teardown failed.
        reason: String,
        /// What the workload measured before teardown failed.
        observed: Box<crate::ObservedRun>,
    },
    /// The attempt outlived its declared lifetime and did not tear down.
    Expired {
        /// The workload's measurements, when only the teardown ran out of time.
        observed: Option<Box<crate::ObservedRun>>,
    },
}

/// Runs one attempt's work under its deadline, then tears it down in the grace.
///
/// The body is bounded by the declared deadline alone, so a provisioning or
/// readiness call cannot consume the teardown grace. Teardown receives the
/// grace as its own bound. A body that overruns is abandoned to the
/// campaign-tagged reconciliation sweep.
pub(super) fn run_bounded(
    runtime: &tokio::runtime::Runtime,
    call: &AttemptCall<'_>,
) -> Result<crate::ObservedRun, BoundedOutcome> {
    let body_limit = call.deadline.saturating_duration_since(Instant::now());
    let body = runtime.block_on(async {
        tokio::time::timeout(
            body_limit,
            call.orchestrator
                .execute_phases(call.request, call.source, call.rendered),
        )
        .await
    });
    let (handle, observed) = match body {
        Ok(Ok(completed)) => completed,
        Ok(Err(err)) => return Err(BoundedOutcome::Failed(format!("run failed: {err}"))),
        Err(_elapsed) => return Err(BoundedOutcome::Expired { observed: None }),
    };
    let teardown_deadline = call
        .deadline
        .checked_add(TEARDOWN_GRACE)
        .unwrap_or(call.deadline);
    let grace = teardown_deadline.saturating_duration_since(Instant::now());
    match runtime.block_on(async {
        tokio::time::timeout(grace, call.orchestrator.teardown_observed(handle)).await
    }) {
        Ok(Ok(())) => Ok(observed),
        Ok(Err(err)) => Err(BoundedOutcome::TeardownFailed {
            reason: format!("teardown failed: {err}"),
            observed: Box::new(observed),
        }),
        Err(_elapsed) => Err(BoundedOutcome::Expired {
            observed: Some(Box::new(observed)),
        }),
    }
}

/// Describes a failure that kept the attempt's own known resources.
fn attempt_failure(
    reason: impl Into<String>,
    lifecycle: &Arc<RecordingSink>,
) -> super::ports::AttemptFailure {
    super::ports::AttemptFailure {
        reason: reason.into(),
        resource_ids: lifecycle.created_ids(),
        allocation_uncertain: lifecycle.allocation_uncertain(),
        partial: None,
    }
}

impl ScalewayDriver {
    /// Maps a bounded attempt's outcome onto a failure the harness records.
    pub(super) fn bounded_output(
        &self,
        outcome: Result<crate::ObservedRun, BoundedOutcome>,
        lifecycle: &Arc<RecordingSink>,
        context: &FailureContext<'_>,
    ) -> Result<crate::ObservedRun, super::ports::AttemptFailure> {
        match outcome {
            Ok(output) => Ok(output),
            Err(BoundedOutcome::Failed(reason)) => Err(attempt_failure(reason, lifecycle)),
            Err(BoundedOutcome::TeardownFailed { reason, observed }) => Err(attach_partial(
                attempt_failure(reason, lifecycle),
                context,
                &observed,
            )),
            Err(BoundedOutcome::Expired { observed }) => {
                let mut failure = self.expired_attempt(context.campaign_id, lifecycle);
                if let Some(completed) = observed.as_deref() {
                    failure = attach_partial(failure, context, completed);
                }
                Err(failure)
            }
        }
    }

    /// Reconciles an attempt that outlived its lifetime before it failed.
    ///
    /// The orchestrator's own teardown did not run, so the campaign's tag is
    /// used to find and delete whatever the attempt created. A successful
    /// sweep verifies that nothing carrying the tag remains, which is the
    /// strongest statement available without the instance handle.
    fn expired_attempt(
        &self,
        campaign_id: &str,
        lifecycle: &Arc<RecordingSink>,
    ) -> super::ports::AttemptFailure {
        match self.sweep(campaign_id) {
            Ok(report) if report.residual_ids.is_empty() => super::ports::AttemptFailure {
                reason: String::from(
                    "the attempt exceeded its declared lifetime before teardown completed; a \
                     reconciliation sweep removed every resource it could see, but a cancelled \
                     create request may still complete after the sweep, so the zone must be \
                     reconciled for late arrivals",
                ),
                resource_ids: lifecycle.created_ids(),
                // A create cancelled by the deadline may still reach the provider.
                allocation_uncertain: true,
                partial: None,
            },
            Ok(report) => super::ports::AttemptFailure {
                reason: String::from(
                    "the attempt exceeded its declared lifetime before teardown completed, and \
                     the reconciliation sweep could not delete every campaign-tagged resource",
                ),
                resource_ids: report.residual_ids,
                allocation_uncertain: true,
                partial: None,
            },
            Err(reason) => super::ports::AttemptFailure {
                reason: format!(
                    "the attempt exceeded its declared lifetime before teardown completed, and \
                     the reconciliation sweep failed: {reason}"
                ),
                resource_ids: lifecycle.created_ids(),
                allocation_uncertain: true,
                partial: None,
            },
        }
    }
}

/// Adds the workload's measurements to a failure that has none.
fn attach_partial(
    mut failure: AttemptFailure,
    context: &FailureContext<'_>,
    observed: &ObservedRun,
) -> AttemptFailure {
    let reason = failure.reason.clone();
    let resource_ids = failure.resource_ids.clone();
    let facts = ResidualFacts {
        resource_ids: &resource_ids,
        allocation_uncertain: failure.allocation_uncertain,
    };
    let measured = partial_record(context, &reason, observed, facts);
    failure.partial = Some(Box::new(measured));
    failure
}

/// The facts a failure needs to preserve what the attempt measured.
pub(super) struct FailureContext<'a> {
    /// Campaign the attempt belongs to.
    pub(super) campaign_id: &'a str,
    /// The planned attempt.
    pub(super) attempt: &'a PlannedAttempt,
    /// The provider request.
    pub(super) request: &'a InstanceRequest,
    /// The workspace whose pin the record carries.
    pub(super) source: &'a Utf8PathBuf,
    /// The rsync binary used to re-pin the workspace.
    pub(super) rsync_bin: &'a str,
    /// The pin taken before the workload ran.
    pub(super) tree: &'a TreePin,
    /// The phase observations taken so far.
    pub(super) observer: &'a RecordingObserver,
    /// When the attempt started, for the partial record's lifetime.
    pub(super) started: Instant,
}

/// The cleanup facts a partial record carries.
#[derive(Clone, Copy)]
struct ResidualFacts<'a> {
    /// Provider identifiers the attempt is known to have created.
    resource_ids: &'a [String],
    /// Whether a create may have produced an unidentified resource.
    allocation_uncertain: bool,
}

/// Builds a partial-failure record from a completed workload.
///
/// Teardown is unverified by construction: this is only called on a failure
/// path, so the caller's cleanup evidence is a doubt even when the resource
/// identifiers are known.
fn partial_record(
    context: &FailureContext<'_>,
    reason: &str,
    observed: &crate::ObservedRun,
    facts: ResidualFacts<'_>,
) -> crate::bench::record::PartialFailureRecord {
    super::partial::record(
        super::partial::PartialInputs {
            campaign_id: context.campaign_id,
            run_id: &super::scaleway_facts::run_identifier(
                &super::ids::CampaignId(context.campaign_id),
                context.attempt,
            ),
            attempt: context.attempt,
            location: &context.request.zone,
            total_nanos: elapsed_nanos(context.started.elapsed()),
            outcome: super::scaleway_facts::outcome_of(&observed.output),
            observations: &context.observer.observations(),
            reason: reason.to_owned(),
            source: context.source,
            rsync_bin: context.rsync_bin,
            tree: context.tree,
        },
        facts.resource_ids.to_vec(),
        facts.allocation_uncertain,
    )
}

/// The inputs one bounded attempt call needs.
pub(super) struct AttemptCall<'a> {
    /// The orchestrator that runs the attempt.
    pub(super) orchestrator: &'a RunOrchestrator<ScalewayBackend, DeadlineCommandRunner>,
    /// The instance request to create.
    pub(super) request: &'a InstanceRequest,
    /// The workspace to synchronize.
    pub(super) source: &'a Utf8PathBuf,
    /// The rendered command to run.
    pub(super) rendered: &'a str,
    /// Absolute time the attempt's work must finish by.
    pub(super) deadline: Instant,
}

#[cfg(test)]
mod tests {
    //! Regression tests for failures that must not discard paid work.

    use super::*;
    use crate::{
        backend::InstanceRequest,
        bench::record::{RunOutcome, RunRole, TreePin},
        sync::RemoteCommandOutput,
    };

    /// Returns a placeholder tree pin; no workspace is read.
    fn tree_pin() -> TreePin {
        TreePin {
            remote: String::from("git@github.com:leynos/mriya.git"),
            commit: String::from("abc"),
            tree_digest: String::from("def"),
            dirty: false,
            size_bytes: 1,
            file_count: 1,
        }
    }

    /// Returns the attempt whose teardown failed.
    fn attempt() -> PlannedAttempt {
        PlannedAttempt {
            workload_id: String::from("cold-build"),
            repetition: 2,
            role: RunRole::Timed,
            provider: String::from("scaleway"),
            product: String::from("DEV1-S"),
            planned_lifetime_nanos: 1,
            estimated_micros: 1,
        }
    }

    /// Returns a request for the attempt; no provider is contacted.
    fn request() -> InstanceRequest {
        InstanceRequest {
            image_label: String::from("ubuntu"),
            instance_type: String::from("DEV1-S"),
            zone: String::from("fr-par-1"),
            project_id: String::from("project"),
            organisation_id: None,
            architecture: String::from("x86_64"),
            volume_id: None,
            boot_volume: crate::boot_volume::BootVolumeRequest::default(),
            cloud_init_user_data: None,
        }
    }

    #[test]
    fn a_teardown_failure_keeps_the_completed_workload() {
        let tree = tree_pin();
        let source = Utf8PathBuf::from("/tmp/bench-source");
        let attempt = attempt();
        let request = request();
        let observer = RecordingObserver::default();
        let context = FailureContext {
            campaign_id: "c",
            attempt: &attempt,
            request: &request,
            source: &source,
            rsync_bin: "rsync",
            tree: &tree,
            observer: &observer,
            started: Instant::now(),
        };
        let finished = ObservedRun {
            output: RemoteCommandOutput {
                exit_code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            },
            pre_stdout: None,
            post_stdout: None,
        };
        let lifecycle = Arc::new(RecordingSink::default());
        let failure = attach_partial(
            attempt_failure(String::from("teardown failed"), &lifecycle),
            &context,
            &finished,
        );
        let partial = failure.partial.expect("the workload measurements survive");
        assert_eq!(partial.run_id, "c/scaleway/DEV1-S/cold-build/2");
        assert_eq!(
            partial.outcome,
            Some(RunOutcome::Completed {
                exit_code: 0,
                correctness_passed: true,
            })
        );
        assert!(!partial.cleanup_verified, "a failed teardown is a doubt");
        assert_eq!(partial.reason, "teardown failed");
    }
}
