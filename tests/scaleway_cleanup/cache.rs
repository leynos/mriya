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

/// Removes the scenario cache, failing the test when removal itself fails.
fn remove_cache_or_fail(
    backend: &ScalewayBackend,
    cache: &VolumeHandle,
    cache_ledger: &ResourceLedger,
    label: &str,
) {
    if let Err(reason) = always_remove_cache(backend, cache, cache_ledger) {
        LiveOutcome::Failed(reason).enforce(label);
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

/// Inputs for one cache-marker run.
#[derive(Clone, Copy)]
struct MarkerRun<'a> {
    /// Live backend.
    backend: &'a ScalewayBackend,
    /// SSH syncer used by the orchestrator.
    syncer: &'a mriya::sync::Syncer<ProcessCommandRunner>,
    /// Instance request with the cache attached.
    request: &'a InstanceRequest,
    /// Remote command to execute.
    command: &'a str,
    /// Cache created for the scenario.
    cache: &'a VolumeHandle,
    /// Ledger that owns the cache.
    cache_ledger: &'a ResourceLedger,
    /// Scenario label used in a failure report.
    label: &'a str,
}

/// Runs one marker case and removes the cache if inventory setup fails.
fn run_marker_case(case: MarkerRun<'_>) -> Option<CapturedRun> {
    match run_with_cache(case.backend, case.syncer, case.request, case.command) {
        Ok(pair) => Some(pair),
        Err(outcome) => {
            remove_cache_or_fail(case.backend, case.cache, case.cache_ledger, case.label);
            outcome.enforce(case.label);
            None
        }
    }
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

#[test]
fn a_retained_cache_keeps_its_marker_across_runs() {
    let _guard = live_guard();
    let backend = require_live!(backend());
    let syncer = require_live!(live_syncer());
    let request = require_live!(default_request(&backend));

    let (cache, cache_ledger) =
        require_cache_live!(create_cache(&backend, "mriya-live-marker-cache", &request));

    // `mriya init` formats the volume; this scenario does it inside the first
    // run so it can also write the marker.
    let (write_command, read_command) = marker_commands(&cache);

    let mut request_with_cache = request;
    request_with_cache.volume_id = Some(cache.id.clone());

    let Some((first, first_cleanup)) = run_marker_case(MarkerRun {
        backend: &backend,
        syncer: &syncer,
        request: &request_with_cache,
        command: &write_command,
        cache: &cache,
        cache_ledger: &cache_ledger,
        label: "first marker run",
    }) else {
        return;
    };
    if let Some(outcome) = run_permission_reason(&first) {
        // A cache this test created must be removed even when the scenario
        // cannot run; a failed removal is a real residue, not a skip.
        remove_cache_or_fail(&backend, &cache, &cache_ledger, "marker write");
        outcome.enforce("marker write");
        return;
    }

    // Both runs are captured before anything panics: an assertion failure must
    // not strand the cache this test created.
    // A failed first run is not retried; the assertions below report it.
    let first_wrote = first
        .as_ref()
        .is_ok_and(|written| written.output.exit_code == Some(0));
    let second = if first_wrote {
        run_marker_case(MarkerRun {
            backend: &backend,
            syncer: &syncer,
            request: &request_with_cache,
            command: &read_command,
            cache: &cache,
            cache_ledger: &cache_ledger,
            label: "second marker run",
        })
    } else {
        Some((
            Err(mriya::RunError::Provision(ScalewayBackendError::Provider {
                message: String::from("the first run did not complete"),
            })),
            None,
        ))
    };
    let Some((second_result, second_cleanup)) = second else {
        return;
    };
    let removal = always_remove_cache(&backend, &cache, &cache_ledger);

    if let Err(reason) = removal {
        LiveOutcome::Failed(reason).enforce("marker cache removal");
    }
    assert_marker_survived(
        first,
        first_cleanup.as_ref(),
        second_result,
        second_cleanup.as_ref(),
    );
}
