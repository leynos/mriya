//! Live cleanup scenarios that compare project-wide inventory.
//!
//! Every case cleans up before it inspects or asserts the outcome, so a
//! failure cannot strand a billable resource merely because an assertion ran
//! first. The inventory comparison still runs for a failed scenario.

use mriya::{
    Backend,
    CancelHandle,
    Cancellation,
    Disposition,
    ResourceKind,
    ResourceLedger,
    RunOrchestrator,
    ScalewayBackend,
    ScalewayBackendError,
    sync::ProcessCommandRunner,
};

use super::{
    cache::{always_remove_cache, create_cache},
    support::{
        LiveOutcome,
        LiveRunResult,
        backend,
        block_on,
        cancel_after,
        classify_backend_error,
        default_request,
        expect_cleanup,
        live_guard,
        live_syncer,
        permission_reason,
        run_permission_reason,
        scope_of,
        with_cleanup,
        with_inventory,
    },
};

#[test]
fn cleanup_after_a_successful_run_leaves_no_residue() {
    let _guard = live_guard();
    let backend = require_live!(backend());
    let scope = require_live!(scope_of(&backend));
    let request = require_live!(default_request(&backend));
    let ledger = ResourceLedger::in_memory(scope.clone());

    let outcome = with_inventory(&backend, &scope, || {
        let created = block_on(backend.create(&request, &ledger));
        // A create failure that still allocated a server, and a readiness
        // failure, must both be followed by cleanup.
        let ready = created
            .as_ref()
            .ok()
            .map(|handle| block_on(backend.wait_for_ready(handle)));
        let cleanup = expect_cleanup(&backend, &ledger, "run");
        if let Err(error) = created {
            cleanup?;
            return Err(classify_backend_error(&error));
        }
        cleanup?;
        match ready.expect("a created handle has a readiness result") {
            Ok(_) => Ok(()),
            Err(error) => Err(classify_backend_error(&error)),
        }
    });
    outcome.enforce("successful run");
}

/// The failing run shape a live scenario exercises.
#[derive(Clone, Copy)]
enum FailureCase {
    /// The remote command exits with status 7.
    Remote,
    /// The source path does not exist, so synchronization fails.
    Sync,
    /// A signal interrupts the run.
    Cancelled,
}

impl FailureCase {
    /// The source path the run uses.
    fn source(self) -> camino::Utf8PathBuf {
        match self {
            Self::Sync => camino::Utf8PathBuf::from("/nonexistent/mriya-live-sync-source"),
            Self::Remote | Self::Cancelled => camino::Utf8PathBuf::from("."),
        }
    }

    /// The remote command the run executes.
    fn command(self) -> &'static str {
        match self {
            Self::Remote => "exit 7",
            Self::Sync => "true",
            Self::Cancelled => "sleep 60",
        }
    }

    /// The scenario label used in a failure report.
    fn label(self) -> &'static str {
        match self {
            Self::Remote => "remote failure",
            Self::Sync => "sync failure",
            Self::Cancelled => "cancelled run",
        }
    }

    /// Requires the run to end in the failure this case induces.
    fn check(self, result: LiveRunResult) -> Result<(), LiveOutcome> {
        match (self, result) {
            (Self::Remote, Ok(outcome)) if outcome.output.exit_code == Some(7) => Ok(()),
            (Self::Remote, Ok(outcome)) => Err(LiveOutcome::Failed(format!(
                "expected remote status 7, got {:?}",
                outcome.output.exit_code
            ))),
            (Self::Sync, Err(mriya::RunError::Sync { .. }))
            | (Self::Cancelled, Err(mriya::RunError::Cancelled(_))) => Ok(()),
            (Self::Sync, Ok(_)) => Err(LiveOutcome::Failed(String::from(
                "the run unexpectedly synchronized a missing source",
            ))),
            (Self::Cancelled, Ok(_)) => Err(LiveOutcome::Failed(String::from(
                "the cancellation did not interrupt the run",
            ))),
            (_, Err(error)) => Err(LiveOutcome::Failed(format!(
                "the run failed before the intended outcome: {error}"
            ))),
        }
    }
}

#[test]
fn cleanup_after_failing_runs_leaves_no_residue() {
    let _guard = live_guard();
    let backend = require_live!(backend());
    let syncer = require_live!(live_syncer());
    let scope = require_live!(scope_of(&backend));
    let request = require_live!(default_request(&backend));

    for case in [
        FailureCase::Remote,
        FailureCase::Sync,
        FailureCase::Cancelled,
    ] {
        let outcome = with_inventory(&backend, &scope, || {
            let ledger = ResourceLedger::in_memory(scope.clone());
            let orchestrator: RunOrchestrator<ScalewayBackend, ProcessCommandRunner> =
                RunOrchestrator::new(backend.clone(), syncer.clone());
            let source = case.source();
            let (result, canceller_thread) = if matches!(case, FailureCase::Cancelled) {
                let (handle, cancellation) =
                    CancelHandle::channel(mriya::sync::kill_active_children);
                let canceller_thread = cancel_after(handle, std::time::Duration::from_secs(10));
                let result = block_on(orchestrator.execute_owned(mriya::run::RunInputs {
                    request: &request,
                    ledger: &ledger,
                    source: (&source).into(),
                    remote_command: case.command(),
                    cancellation: &cancellation,
                }));
                (result, Some(canceller_thread))
            } else {
                let cancellation = Cancellation::never();
                let result = block_on(orchestrator.execute_owned(mriya::run::RunInputs {
                    request: &request,
                    ledger: &ledger,
                    source: (&source).into(),
                    remote_command: case.command(),
                    cancellation: &cancellation,
                }));
                (result, None)
            };
            if let Some(thread) = canceller_thread {
                thread.join().ok();
            }
            if let Some(outcome) = run_permission_reason(&result) {
                return Err(outcome);
            }
            case.check(result)
        });
        outcome.enforce(case.label());
    }
}

#[test]
fn a_nonexistent_cache_id_is_rejected_without_leaving_a_server() {
    let _guard = live_guard();
    let backend = require_live!(backend());
    let scope = require_live!(scope_of(&backend));
    let mut request = require_live!(default_request(&backend));
    request.volume_id = Some(String::from("11111111-2222-3333-4444-555555555555"));
    let ledger = ResourceLedger::in_memory(scope.clone());

    let outcome = with_inventory(&backend, &scope, || {
        let created = block_on(backend.create(&request, &ledger));
        // Cleanup runs before any assertion: a create that unexpectedly
        // succeeded must not leave its server allocated.
        let cleanup = expect_cleanup(&backend, &ledger, "run");
        let Err(error) = created else {
            // Cleanup still gates the result: a cleanup failure is residue
            // even though the create should not have succeeded.
            return with_cleanup(
                cleanup,
                Err(LiveOutcome::Failed(String::from(
                    "a nonexistent cache volume must be rejected",
                ))),
            );
        };
        // A permission denial skips only when cleanup succeeded; a cleanup
        // failure is reported rather than hidden behind the skip.
        let result = permission_reason(&error).map_or_else(
            || {
                if matches!(error, ScalewayBackendError::VolumeNotFound { .. }) {
                    Ok(())
                } else {
                    Err(LiveOutcome::Failed(format!(
                        "expected VolumeNotFound, got {error:?}"
                    )))
                }
            },
            Err,
        );
        with_cleanup(cleanup, result)
    });
    outcome.enforce("nonexistent cache id");
}

#[test]
fn repeated_cleanup_treats_absence_as_success() {
    let _guard = live_guard();
    let backend = require_live!(backend());
    let scope = require_live!(scope_of(&backend));
    let request = require_live!(default_request(&backend));
    let ledger = ResourceLedger::in_memory(scope.clone());

    let outcome = with_inventory(&backend, &scope, || {
        let created = block_on(backend.create(&request, &ledger))
            .map_err(|error| classify_backend_error(&error));
        // A create that records a server and then fails must still be cleaned;
        // propagating the error with `?` would leave the server allocated.
        let first = expect_cleanup(&backend, &ledger, "first");
        // A failed first cleanup is residue and outranks a create-side skip.
        with_cleanup(first, created.map(|_handle| ()))?;
        expect_cleanup(&backend, &ledger, "repeated")
    });
    outcome.enforce("repeated cleanup");
}

#[test]
fn a_retained_cache_survives_cleanup() {
    let _guard = live_guard();
    let backend = require_live!(backend());
    let scope = require_live!(scope_of(&backend));
    let request = require_live!(default_request(&backend));

    let (cache, cache_ledger) =
        require_cache_live!(create_cache(&backend, "mriya-live-cache", &request));
    let run_ledger = ResourceLedger::in_memory(scope.clone());
    let mut request_with_cache = request;
    request_with_cache.volume_id = Some(cache.id.clone());

    let outcome = with_inventory(&backend, &scope, || {
        let created = block_on(backend.create(&request_with_cache, &run_ledger))
            .map_err(|error| classify_backend_error(&error));
        // Cleanup runs before the result is inspected, so a create failure
        // cannot strand the server it may have recorded.
        let cleanup = expect_cleanup(&backend, &run_ledger, "run");
        // A cleanup failure is residue whatever the create reported, so it is
        // combined before the create outcome can return a skip.
        with_cleanup(cleanup, created.map(|_handle| ()))?;
        let disposition = run_ledger
            .find(ResourceKind::InstanceVolume, &cache.id)
            .map(|entry| entry.disposition);
        if disposition != Some(Disposition::Retained) {
            return Err(LiveOutcome::Failed(format!(
                "the cache must be recorded as retained, got {disposition:?}"
            )));
        }
        Ok(())
    });
    // The cache outlives the scenario, so it is removed on every path.
    let removal = always_remove_cache(&backend, &cache, &cache_ledger);
    match (outcome, removal) {
        (LiveOutcome::Failed(reason), _) | (_, Err(reason)) => {
            LiveOutcome::Failed(reason).enforce("retained cache");
        }
        (LiveOutcome::Skip(reason), Ok(())) => LiveOutcome::Skip(reason).enforce("retained cache"),
        (LiveOutcome::Passed, Ok(())) => {}
    }
}
