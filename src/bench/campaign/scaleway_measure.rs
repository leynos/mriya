//! The measurement half of the Scaleway driver.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// Extra time allowed for teardown after an attempt's declared lifetime.
const TEARDOWN_GRACE: Duration = Duration::from_secs(300);

use camino::Utf8PathBuf;

use super::{
    PlannedAttempt,
    ids::{CommandVector, WorkloadId},
    scaleway_driver::{DriverResult, ScalewayDriver},
    scaleway_facts::{bounded_command, elapsed_nanos, shell_escape, workload_command},
    tree_pin::tree_pin,
};
use crate::{
    RunOrchestrator,
    ScalewayBackend,
    backend::InstanceRequest,
    bench::{
        lifecycle::RecordingSink,
        observe::{Observation, RecordedObservation, RecordingObserver, RunObserver},
        probe::probe_command,
        record::TreePin,
    },
    sync::{DeadlineCommandRunner, Syncer},
};

/// Everything one attempt measured, before it is turned into a record.
pub(super) struct Measurement {
    /// The tree pin taken before the workload ran.
    pub(super) tree: TreePin,
    /// The command vector the workload ran.
    pub(super) command: Vec<String>,
    /// The attempt's wall-clock lifetime.
    pub(super) total_nanos: u64,
    /// Standard output of the pre-workload probe.
    pub(super) probe_stdout: String,
    /// The workload's own output.
    pub(super) output: crate::sync::RemoteCommandOutput,
    /// Every phase observation, in order.
    pub(super) observations: Vec<RecordedObservation>,
    /// Provider identifiers the attempt created.
    pub(super) resource_ids: Vec<String>,
}

/// Returns the current working directory as a UTF-8 path.
pub(crate) fn current_directory() -> DriverResult<Utf8PathBuf> {
    let directory = std::env::current_dir().map_err(|err| format!("working directory: {err}"))?;
    Utf8PathBuf::from_path_buf(directory)
        .map_err(|bad| format!("working directory is not UTF-8: {}", bad.display()))
}

impl ScalewayDriver {
    /// Executes one attempt and returns everything it measured.
    pub(super) fn measure(
        &self,
        campaign_id: &str,
        attempt: &PlannedAttempt,
        request: &InstanceRequest,
    ) -> Result<Measurement, super::ports::AttemptFailure> {
        let lifecycle = Arc::new(RecordingSink::default());
        let backend = self
            .backend(campaign_id, Some(lifecycle.clone()))
            .map_err(super::ports::AttemptFailure::without_resources)?;
        let prepared = PreparedAttempt::new(attempt, &self.sync_config.rsync_bin)?;
        // One absolute deadline covers provisioning, probes, synchronization
        // and the workload: every remote command is killed once it passes, so
        // preparation cannot buy the workload extra time. Only teardown gets
        // the grace period beyond it.
        let started = Instant::now();
        let deadline = attempt_deadline(started, attempt.planned_lifetime_nanos)?;
        let syncer = Syncer::new(
            self.sync_config.clone(),
            DeadlineCommandRunner::new(deadline),
        )
        .map_err(|err| super::ports::AttemptFailure::without_resources(format!("syncer: {err}")))?;
        let observer = Arc::new(RecordingObserver::default());
        let probe = probe_command(&self.sync_config.volume_mount_path);
        let orchestrator = RunOrchestrator::new(backend, syncer)
            .with_observer(Box::new(SharedObserver(observer.clone())))
            .with_pre_workload_command(probe.clone())
            .with_post_workload_command(probe);
        let attempt_output = match self.bounded_output(
            campaign_id,
            run_bounded(
                &prepared.runtime,
                &AttemptCall {
                    orchestrator: &orchestrator,
                    request,
                    source: &prepared.source,
                    rendered: &prepared.rendered,
                    deadline,
                },
            ),
            &lifecycle,
        ) {
            Ok(output) => output,
            Err(mut failure) => {
                failure.reason.push_str("; ");
                failure
                    .reason
                    .push_str(&super::scaleway_facts::measurement_summary(
                        started.elapsed(),
                        &observer.observations(),
                    ));
                return Err(failure);
            }
        };
        let total_nanos = elapsed_nanos(started.elapsed());
        prepared.finish(
            attempt_output,
            total_nanos,
            &MeasurementSeams {
                observer: &observer,
                lifecycle: &lifecycle,
                campaign_id,
                attempt,
                request,
            },
        )
    }
}

/// The local facts and runtime an attempt needs before it allocates.
struct PreparedAttempt {
    /// The workspace to synchronize.
    source: Utf8PathBuf,
    /// The pin taken before the workload runs.
    tree: TreePin,
    /// The command vector the record carries.
    command: Vec<String>,
    /// The command line the remote shell runs.
    rendered: String,
    /// The runtime that drives the asynchronous phases.
    runtime: tokio::runtime::Runtime,
    /// The rsync binary used to list the transferred content.
    rsync_bin: String,
}

/// The observation seams one finished attempt reports through.
struct MeasurementSeams<'a> {
    /// Records the phase timings.
    observer: &'a RecordingObserver,
    /// Records the resources the attempt created.
    lifecycle: &'a Arc<RecordingSink>,
    /// Campaign the attempt belongs to.
    campaign_id: &'a str,
    /// The planned attempt.
    attempt: &'a PlannedAttempt,
    /// The provider request.
    request: &'a InstanceRequest,
}

impl PreparedAttempt {
    /// Reads the local workspace facts and builds the runtime.
    fn new(
        attempt: &PlannedAttempt,
        rsync_bin: &str,
    ) -> Result<Self, super::ports::AttemptFailure> {
        let source =
            current_directory().map_err(super::ports::AttemptFailure::without_resources)?;
        // The pin is taken before the workload runs, so a checkout that moves
        // during the attempt cannot be recorded as the code that ran.
        let tree = tree_pin(&source, rsync_bin)
            .map_err(super::ports::AttemptFailure::without_resources)?;
        let workload = workload_command(&WorkloadId(&attempt.workload_id))
            .map_err(super::ports::AttemptFailure::without_resources)?;
        // The declared lifetime is enforced on the guest, so an overrunning
        // workload is stopped and torn down rather than billed indefinitely.
        // The wrapper is part of the recorded command vector.
        let command = bounded_command(&CommandVector(&workload), attempt.planned_lifetime_nanos);
        let rendered = shell_escape(&CommandVector(&command));
        let runtime = tokio::runtime::Runtime::new().map_err(|err| {
            super::ports::AttemptFailure::without_resources(format!("async runtime: {err}"))
        })?;
        Ok(Self {
            source,
            tree,
            command,
            rendered,
            runtime,
            rsync_bin: rsync_bin.to_owned(),
        })
    }

    /// Turns the attempt's output into a measurement, or names what is missing.
    fn finish(
        self,
        attempt_output: crate::ObservedRun,
        total_nanos: u64,
        seams: &MeasurementSeams<'_>,
    ) -> Result<Measurement, super::ports::AttemptFailure> {
        // The run completed and its teardown was verified, so a later failure
        // leaves nothing behind and is reported without resource identifiers.
        let probe_stdout = attempt_output.pre_stdout.ok_or_else(|| {
            super::ports::AttemptFailure::without_resources(
                "the pre-workload probe produced no output",
            )
        })?;
        // If the checkout moved while the attempt ran, the record's pin no
        // longer describes what was synchronized, so the attempt fails, but the
        // measurements it did take are still persisted.
        let after = tree_pin(&self.source, &self.rsync_bin)
            .map_err(super::ports::AttemptFailure::without_resources)?;
        if after != self.tree {
            let observations = seams.observer.observations();
            return Err(super::partial::measured_failure(
                super::partial::PartialInputs {
                    campaign_id: seams.campaign_id,
                    run_id: &super::scaleway_facts::run_identifier(
                        &super::ids::CampaignId(seams.campaign_id),
                        seams.attempt,
                    ),
                    attempt: seams.attempt,
                    location: &seams.request.zone,
                    total_nanos,
                    outcome: super::scaleway_facts::outcome_of(&attempt_output.output),
                    observations: &observations,
                    reason: String::from(
                        "the working tree changed while the attempt ran, so its record could not \
                         name the code that was measured",
                    ),
                },
                seams.lifecycle.created_ids(),
                seams.lifecycle.allocation_uncertain(),
            ));
        }
        Ok(Measurement {
            tree: self.tree,
            command: self.command,
            total_nanos,
            probe_stdout,
            output: attempt_output.output,
            observations: seams.observer.observations(),
            resource_ids: seams.lifecycle.created_ids(),
        })
    }
}

/// Returns the absolute deadline an attempt must finish its work by.
pub(crate) fn attempt_deadline(
    started: Instant,
    lifetime_nanos: u64,
) -> Result<Instant, super::ports::AttemptFailure> {
    started
        .checked_add(Duration::from_nanos(lifetime_nanos))
        .ok_or_else(|| {
            super::ports::AttemptFailure::without_resources(
                "the attempt's declared lifetime is too long to represent",
            )
        })
}

/// Adapts an `Arc<RecordingObserver>` to the orchestrator's boxed observer.
pub(crate) struct SharedObserver(pub(crate) Arc<RecordingObserver>);

impl RunObserver for SharedObserver {
    fn observe(&self, observation: Observation<'_>) { self.0.observe(observation); }
}

/// How a bounded attempt ended when it did not return an observed run.
enum BoundedOutcome {
    /// The attempt returned an error of its own.
    Failed(String),
    /// The attempt outlived its declared lifetime and did not tear down.
    Expired,
}

/// Runs one attempt's work under its deadline, then tears it down in the grace.
///
/// The body is bounded by the declared deadline alone, so a provisioning or
/// readiness call cannot consume the teardown grace. Teardown receives the
/// grace as its own bound. A body that overruns is abandoned to the
/// campaign-tagged reconciliation sweep.
fn run_bounded(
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
        Err(_elapsed) => return Err(BoundedOutcome::Expired),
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
        Ok(Err(err)) => Err(BoundedOutcome::Failed(format!("teardown failed: {err}"))),
        Err(_elapsed) => Err(BoundedOutcome::Expired),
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
    fn bounded_output(
        &self,
        campaign_id: &str,
        outcome: Result<crate::ObservedRun, BoundedOutcome>,
        lifecycle: &Arc<RecordingSink>,
    ) -> Result<crate::ObservedRun, super::ports::AttemptFailure> {
        match outcome {
            Ok(output) => Ok(output),
            Err(BoundedOutcome::Failed(reason)) => Err(attempt_failure(reason, lifecycle)),
            Err(BoundedOutcome::Expired) => Err(self.expired_attempt(campaign_id, lifecycle)),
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

/// The inputs one bounded attempt call needs.
struct AttemptCall<'a> {
    /// The orchestrator that runs the attempt.
    orchestrator: &'a RunOrchestrator<ScalewayBackend, DeadlineCommandRunner>,
    /// The instance request to create.
    request: &'a InstanceRequest,
    /// The workspace to synchronize.
    source: &'a Utf8PathBuf,
    /// The rendered command to run.
    rendered: &'a str,
    /// Absolute time the attempt's work must finish by.
    deadline: Instant,
}
