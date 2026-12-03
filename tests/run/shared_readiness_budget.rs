//! One bootstrap budget covers the TCP wait and authentication.
//!
//! A slow TCP pre-gate must leave only the remaining time for authentication,
//! so a host cannot spend the TCP budget and then a second full budget on
//! authentication.

use std::time::Duration;

use mriya::{RunError, RunOrchestrator, sync::Syncer};

use super::test_helpers::build_run_context;

#[test]
fn a_slow_tcp_wait_leaves_only_the_remaining_readiness_budget() {
    let context = build_run_context().expect("the run fixture should build");
    context.backend.delay_wait(Duration::from_secs(295));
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
            assert_eq!(source.attempts(), 1, "only the remaining 5 s is probed");
            assert!(
                source.reason().contains("5s budget"),
                "the diagnostic must report the remaining budget: {:?}",
                source.reason()
            );
        }
        other => panic!("expected an SSH readiness failure, got {other:?}"),
    }
    assert_eq!(
        context.runner.invocations().len(),
        1,
        "a single probe fits the remaining budget"
    );
}

/// A TCP wait that outlives the shared budget fails before any probe.
#[test]
fn a_tcp_wait_past_the_bootstrap_budget_fails_as_a_bootstrap_timeout() {
    let context = build_run_context().expect("the run fixture should build");
    context.backend.delay_wait(Duration::from_secs(320));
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
        Err(RunError::BootstrapTimeout { message }) => assert!(
            message.contains("300s"),
            "the diagnostic must name the shared budget: {message}"
        ),
        other => panic!("expected a bootstrap timeout, got {other:?}"),
    }
    assert!(
        context.runner.invocations().is_empty(),
        "no probe may run after the bootstrap budget expires"
    );
    assert!(
        context.backend.destroy_calls() > 0,
        "the instance must still be destroyed"
    );
}
