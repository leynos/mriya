//! The production readiness defaults are pinned through the orchestrator.
//!
//! A run that never configures a policy must probe every five seconds for 300
//! seconds. The paused clock makes the whole budget run instantly while still
//! exercising the same retry loop production uses.

use mriya::{RunError, RunOrchestrator, sync::Syncer};

use super::test_helpers::build_run_context;

#[test]
fn the_default_readiness_budget_probes_for_300_seconds() {
    let context = build_run_context().expect("the run fixture should build");
    // More failures than the default budget can consume, ahead of the
    // fixture's queued success.
    for _ in 0..100 {
        context.runner.push_front_exit_code(255);
    }
    let syncer = Syncer::new(context.sync_config.clone(), context.runner.clone())
        .expect("the sync configuration should validate");
    let orchestrator = RunOrchestrator::new(context.backend.clone(), syncer);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("the paused runtime should start");

    let result = runtime.block_on(async {
        orchestrator
            .execute(&context.request, &context.source, "echo ok")
            .await
    });

    match result {
        Err(RunError::SshReadiness { source, .. }) => {
            assert_eq!(source.attempts(), 60, "300 s at one probe per 5 s");
            assert!(
                source.reason().contains("300s"),
                "the diagnostic must report the default budget: {:?}",
                source.reason()
            );
        }
        other => panic!("expected an SSH readiness failure, got {other:?}"),
    }
    assert_eq!(
        context.runner.invocations().len(),
        60,
        "the default budget must make sixty probes"
    );
}
