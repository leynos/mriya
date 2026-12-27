//! Readiness waits are capped at the run lifetime.
//!
//! A host that never becomes ready must not hold the attempt open past its
//! declared lifetime, and the failure must be recorded as an expiry after
//! teardown rather than as a bootstrap timeout.

use std::time::{Duration, Instant};

use mriya::{
    AllocationScope,
    Cancellation,
    ManifestMode,
    RequestRecord,
    ResourceLedger,
    RunError,
    RunGate,
    RunInputs,
    RunManifest,
    RunOrchestrator,
    RunRecorder,
    RunStatus,
    sync::Syncer,
};

use super::test_helpers::build_run_context;

/// Builds the manifest and in-memory ledger for the recorded run.
fn manifest_and_ledger(request: &mriya::InstanceRequest) -> (RunManifest, ResourceLedger) {
    let manifest = RunManifest::new_at(
        "run-readiness-deadline",
        ManifestMode::Run,
        RequestRecord::from_request(request, |kind| kind.label().to_owned()),
        String::from("2026-01-01T00:00:00Z"),
    );
    let ledger = ResourceLedger::in_memory(AllocationScope::new(
        request.zone.clone(),
        request.project_id.clone(),
    ));
    (manifest, ledger)
}

#[test]
fn a_readiness_wait_stops_at_the_run_deadline_and_tears_down() {
    let mut context = build_run_context().expect("the run fixture should build");
    context.request.volume_id = Some(String::from("vol-cache"));
    // Without the cap the readiness waiting could run for the whole bootstrap
    // budget, or here for the full five-second backend delay.
    context.backend.delay_wait(Duration::from_secs(5));
    let syncer = Syncer::new(context.sync_config.clone(), context.runner.clone())
        .expect("the sync configuration should validate");
    // Build the runtime before arming the lifetime: runtime setup must not
    // consume the budget and select the pre-provisioning stop path.
    let runtime = tokio::runtime::Runtime::new().expect("the async runtime should start");
    let deadline = Instant::now() + Duration::from_millis(500);
    let orchestrator = RunOrchestrator::new(context.backend.clone(), syncer)
        .with_gate(RunGate::new(Some(deadline), None));
    let request = context.request.clone();
    let source = context.source.clone();
    let (mut manifest, ledger) = manifest_and_ledger(&request);
    let cancellation = Cancellation::never();
    let started = Instant::now();
    let result = {
        let mut recorder = RunRecorder::new(
            &mut manifest,
            vec![String::from("echo"), String::from("ok")],
        );
        runtime.block_on(orchestrator.execute_recorded(
            &RunInputs {
                request: &request,
                ledger: &ledger,
                source: (&source).into(),
                remote_command: "echo ok",
                cancellation: &cancellation,
                staged: false,
            },
            &mut recorder,
        ))
    };

    assert!(
        matches!(result, Err(RunError::Expired { .. })),
        "a readiness wait stopped at the lifetime must be an expiry: {result:?}"
    );
    assert_eq!(
        manifest.outcome.status,
        RunStatus::Expired,
        "the manifest must record an expired outcome"
    );
    assert_eq!(
        context.backend.events(),
        vec!["destroy"],
        "ownership-aware cleanup must remove the instance"
    );
    assert_eq!(
        context.backend.wait_calls(),
        1,
        "the expiry must be reached during the readiness wait, not before provisioning"
    );
    assert!(
        context
            .backend
            .wait_entry_at()
            .is_some_and(|entered| entered < deadline),
        "readiness must be entered while the declared lifetime is still in the future"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "readiness must not wait out the five-second backend delay: {:?}",
        started.elapsed()
    );
}
