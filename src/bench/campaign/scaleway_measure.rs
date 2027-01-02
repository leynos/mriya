//! The measurement half of the Scaleway driver.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use camino::Utf8PathBuf;

use super::{
    PlannedAttempt,
    ids::{CommandVector, WorkloadId},
    scaleway_bounds::{AttemptCall, FailureContext, run_bounded},
    scaleway_driver::{DriverResult, ScalewayDriver},
    scaleway_facts::{bounded_command, elapsed_nanos, shell_escape, workload_command},
    tree_pin::tree_pin,
};
use crate::{
    RunOrchestrator,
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
            &FailureContext {
                campaign_id,
                attempt,
                request,
                source: &prepared.source,
                rsync_bin: &prepared.rsync_bin,
                tree: &prepared.tree,
                observer: &observer,
                started,
            },
        ) {
            Ok(output) => output,
            Err(failure) => return Err(annotate_failure(failure, started, &observer)),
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

/// Adds the elapsed time and phase summary to a failure's reason.
fn annotate_failure(
    mut failure: super::ports::AttemptFailure,
    started: Instant,
    observer: &RecordingObserver,
) -> super::ports::AttemptFailure {
    failure.reason.push_str("; ");
    failure
        .reason
        .push_str(&super::scaleway_facts::measurement_summary(
            started.elapsed(),
            &observer.observations(),
        ));
    failure
}

/// The local facts and runtime an attempt needs before it allocates.
pub(super) struct PreparedAttempt {
    /// The workspace to synchronize.
    pub(super) source: Utf8PathBuf,
    /// The pin taken before the workload runs.
    pub(super) tree: TreePin,
    /// The command vector the record carries.
    command: Vec<String>,
    /// The command line the remote shell runs.
    rendered: String,
    /// The runtime that drives the asynchronous phases.
    runtime: tokio::runtime::Runtime,
    /// The rsync binary used to list the transferred content.
    pub(super) rsync_bin: String,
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
        let probe_stdout = probe_stdout_for_measurement(
            attempt_output.pre_stdout,
            attempt_output.pre_stdout_truncated,
        )?;
        super::partial::verify_tree(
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
                observations: &seams.observer.observations(),
                reason: String::from(
                    "the working tree changed while the attempt ran, so its record could not name \
                     the code that was measured",
                ),
                source: &self.source,
                rsync_bin: &self.rsync_bin,
                tree: &self.tree,
            },
            seams.lifecycle.created_ids(),
            seams.lifecycle.allocation_uncertain(),
        )?;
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

/// Returns the pre-workload probe output, rejecting a capture that cannot be
/// parsed as a complete probe.
///
/// The probe parser requires every expected `key=value` line, so a truncated
/// capture is a tail rather than a probe report. Rejecting it explicitly keeps
/// the failure a clear capture-limit reason instead of a misleading missing-key
/// parse error. The run's teardown was already verified, so the failure names
/// no resources.
fn probe_stdout_for_measurement(
    probe_stdout: Option<String>,
    truncated: bool,
) -> Result<String, super::ports::AttemptFailure> {
    if truncated {
        return Err(super::ports::AttemptFailure::without_resources(concat!(
            "the pre-workload probe output exceeded the capture limit and was truncated, ",
            "so the probe report could not be read",
        )));
    }
    probe_stdout.ok_or_else(|| {
        super::ports::AttemptFailure::without_resources("the pre-workload probe produced no output")
    })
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

#[cfg(test)]
#[path = "scaleway_measure_tests.rs"]
mod tests;
