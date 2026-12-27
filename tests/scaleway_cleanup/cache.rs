//! Live cache-volume helpers and the marker-survival scenario.
//!
//! A retained cache outlives the run that used it, so these helpers remove it
//! on every path, including after a failed assertion. The marker scenario
//! proves the retained volume's contents survive cleanup rather than only that
//! the ledger records the right disposition.

use mriya::{
    AllocationScope,
    Backend,
    CleanupFailure,
    Disposition,
    InstanceRequest,
    ResourceLedger,
    ResourceRef,
    RunOrchestrator,
    ScalewayBackend,
    ScalewayBackendError,
    VolumeBackend,
    VolumeHandle,
    VolumeRequest,
    sync::ProcessCommandRunner,
};

use super::support::{
    CapturedRun,
    LiveOutcome,
    LiveRunResult,
    backend,
    block_on,
    default_request,
    live_guard,
    live_syncer,
    permission_reason,
    run_permission_reason,
    with_inventory,
};

/// Removes a cache on every path, including after a failed assertion.
pub(super) fn always_remove_cache(
    backend: &ScalewayBackend,
    cache: &VolumeHandle,
    ledger: &ResourceLedger,
) -> Result<(), String> {
    ledger
        .record(
            ResourceRef::instance_volume(&cache.id, &cache.zone),
            Disposition::Owned,
        )
        .map_err(|error| format!("cache record failed: {error}"))?;
    block_on(backend.cleanup(ledger))
        .map(|_| ())
        .map_err(|failure| format!("cache removal failed: {failure}"))
}

/// Creates a volume or reports why the scenario cannot run.
pub(super) fn create_cache(
    backend: &ScalewayBackend,
    name: &str,
    request: &InstanceRequest,
) -> Result<(VolumeHandle, ResourceLedger), LiveOutcome> {
    let scope = AllocationScope::new(request.zone.clone(), request.project_id.clone());
    let ledger = ResourceLedger::in_memory(scope);
    match block_on(backend.create_volume(
        &VolumeRequest::new(
            name,
            10 * 1024 * 1024 * 1024,
            &request.zone,
            &request.project_id,
        ),
        &ledger,
    )) {
        Ok(volume) => Ok((volume, ledger)),
        Err(error) => {
            // The backend contract records allocations on the error path, so
            // the in-memory ledger must be cleaned here or a created volume is
            // left billable with no journal to recover it.
            let cleanup = block_on(backend.cleanup(&ledger));
            match cleanup {
                Ok(_) => Err(permission_reason(&error).unwrap_or_else(|| {
                    LiveOutcome::Failed(format!("could not create the cache volume: {error}"))
                })),
                Err(failure) => Err(LiveOutcome::Failed(format!(
                    "could not create the cache volume: {error}; cleanup also failed: {failure}"
                ))),
            }
        }
    }
}

/// A live run that executes `command` with the cache attached, then cleans up.
fn run_with_cache(
    backend: &ScalewayBackend,
    syncer: &mriya::sync::Syncer<ProcessCommandRunner>,
    request: &InstanceRequest,
    command: &str,
) -> Result<CapturedRun, LiveOutcome> {
    let scope = AllocationScope::new(request.zone.clone(), request.project_id.clone());
    let ledger = ResourceLedger::in_memory(scope.clone());
    let orchestrator: RunOrchestrator<ScalewayBackend, ProcessCommandRunner> =
        RunOrchestrator::new(backend.clone(), syncer.clone());
    let source = camino::Utf8PathBuf::from(".");
    let cancellation = mriya::Cancellation::never();
    let mut captured = None;
    let inventory = with_inventory(backend, &scope, || {
        let result = block_on(orchestrator.execute_owned(mriya::run::RunInputs {
            request,
            ledger: &ledger,
            source: (&source).into(),
            remote_command: command,
            cancellation: &cancellation,
            staged: false,
        }));
        let cleanup = block_on(backend.cleanup(&ledger)).err();
        captured = Some((result, cleanup));
        Ok(())
    });
    match (captured, inventory) {
        (Some(pair), LiveOutcome::Passed) => Ok(pair),
        (_, outcome) => Err(outcome),
    }
}

/// Returns the commands that format the cache, write its marker, and read it.
fn marker_commands(cache: &VolumeHandle) -> (String, String) {
    let device = format!("/dev/disk/by-id/scsi-0SCW_BSSD_{id}", id = cache.id);
    let write_command = format!(
        "sudo mkfs.ext4 -F {device} && sudo mount {device} /mriya && \
         printf mriya-cache-marker | sudo tee /mriya/mriya-marker >/dev/null"
    );
    let read_command =
        String::from("cat /mriya/mriya-marker | grep -q mriya-cache-marker && echo survived");
    (write_command, read_command)
}

/// Asserts both marker runs succeeded and left no cleanup failure.
fn assert_marker_survived(
    first: LiveRunResult,
    first_cleanup: Option<&CleanupFailure>,
    second: LiveRunResult,
    second_cleanup: Option<&CleanupFailure>,
) {
    let written = first.expect("the first run must write the marker");
    assert_eq!(
        written.output.exit_code,
        Some(0),
        "{}",
        written.output.stderr
    );
    assert!(first_cleanup.is_none(), "{first_cleanup:?}");

    let read = second.expect("the second run must read the marker");
    assert_eq!(read.output.exit_code, Some(0), "{}", read.output.stderr);
    assert!(
        read.output.stdout.contains("survived"),
        "the cache marker must survive cleanup: {}",
        read.output.stdout
    );
    assert!(second_cleanup.is_none(), "{second_cleanup:?}");
}

/// Captured results of the marker lifecycle: both runs and their cleanups.
type MarkerRuns = (
    LiveRunResult,
    Option<CleanupFailure>,
    LiveRunResult,
    Option<CleanupFailure>,
);

/// Runs the marker lifecycle inside the supplied inventory scope and removes
/// the cache on every path.
fn run_marker_lifecycle(
    backend: &ScalewayBackend,
    syncer: &mriya::sync::Syncer<ProcessCommandRunner>,
    request: &InstanceRequest,
) -> (Option<MarkerRuns>, LiveOutcome) {
    let scope = AllocationScope::new(request.zone.clone(), request.project_id.clone());
    let mut captured: Option<MarkerRuns> = None;
    let outcome = with_inventory(backend, &scope, || {
        let (cache, cache_ledger) = create_cache(backend, "mriya-live-marker-cache", request)?;
        // `mriya init` formats the volume; this scenario does it inside the
        // first run so it can also write the marker.
        let (write_command, read_command) = marker_commands(&cache);
        let mut request_with_cache = request.clone();
        request_with_cache.volume_id = Some(cache.id.clone());
        let first = match run_with_cache(backend, syncer, &request_with_cache, &write_command) {
            Ok(pair) => pair,
            Err(outcome) => {
                return Err(combine_cache_removal(
                    outcome,
                    always_remove_cache(backend, &cache, &cache_ledger),
                ));
            }
        };
        if let Some(outcome) = run_permission_reason(&first.0) {
            return Err(combine_cache_removal(
                outcome,
                always_remove_cache(backend, &cache, &cache_ledger),
            ));
        }
        let first_wrote = first
            .0
            .as_ref()
            .is_ok_and(|written| written.output.exit_code == Some(0));
        let second = if first_wrote {
            match run_with_cache(backend, syncer, &request_with_cache, &read_command) {
                Ok(pair) => pair,
                Err(outcome) => {
                    return Err(combine_cache_removal(
                        outcome,
                        always_remove_cache(backend, &cache, &cache_ledger),
                    ));
                }
            }
        } else {
            (
                Err(mriya::RunError::Provision(ScalewayBackendError::Provider {
                    message: String::from("the first run did not complete"),
                })),
                None,
            )
        };
        let removal = always_remove_cache(backend, &cache, &cache_ledger);
        captured = Some((first.0, first.1, second.0, second.1));
        match removal {
            Ok(()) => Ok(()),
            Err(reason) => Err(LiveOutcome::Failed(format!(
                "marker cache removal failed: {reason}"
            ))),
        }
    });
    (captured, outcome)
}

#[test]
fn a_retained_cache_keeps_its_marker_across_runs() {
    let _guard = live_guard();
    let backend = require_live!(backend());
    let syncer = require_live!(live_syncer());
    let request = require_live!(default_request(&backend));

    let (captured, outcome) = run_marker_lifecycle(&backend, &syncer, &request);
    match outcome {
        LiveOutcome::Passed => {}
        other => {
            other.enforce("marker cache");
            return;
        }
    }
    let Some((first, first_cleanup, second_result, second_cleanup)) = captured else {
        return;
    };
    assert_marker_survived(
        first,
        first_cleanup.as_ref(),
        second_result,
        second_cleanup.as_ref(),
    );
}

/// Combines a scenario outcome with its cache removal, preferring any failure.
fn combine_cache_removal(outcome: LiveOutcome, removal: Result<(), String>) -> LiveOutcome {
    match (outcome, removal) {
        (LiveOutcome::Failed(reason), _) | (_, Err(reason)) => LiveOutcome::Failed(reason),
        (LiveOutcome::Skip(reason), Ok(())) => LiveOutcome::Skip(reason),
        (LiveOutcome::Passed, Ok(())) => LiveOutcome::Passed,
    }
}
