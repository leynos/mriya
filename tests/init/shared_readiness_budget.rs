//! One bootstrap budget covers the init TCP wait and authentication.
//!
//! A slow TCP pre-gate must leave only the remaining time for authentication,
//! so a helper cannot spend the TCP budget and then a second full budget on
//! authentication.

use std::time::Duration;

use mriya::{InitError, InitOrchestrator, sync::Syncer};

use super::test_helpers::{build_init_context, ledger_for};

#[test]
fn a_slow_tcp_wait_leaves_only_the_remaining_readiness_budget() {
    let context = build_init_context().expect("the init fixture should build");
    context.backend.delay_wait(Duration::from_secs(295));
    for _ in 0..100 {
        context.runner.push_front_exit_code(255);
    }
    let syncer = Syncer::new(context.sync_config.clone(), context.runner.clone())
        .expect("the sync configuration should validate");
    let orchestrator = InitOrchestrator::new(
        context.backend.clone(),
        syncer,
        context.config_store.clone(),
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("the paused runtime should start");

    let result = runtime.block_on(async {
        orchestrator
            .execute(
                &context.request,
                &ledger_for(&context.request),
                &mriya::Cancellation::never(),
            )
            .await
    });

    match result {
        // The failure after the volume exists is annotated with what happened
        // to that volume, so the typed primary sits in the wrapper's cause.
        Err(InitError::AfterVolume { cause, note, .. }) => {
            let Some(primary) = cause.as_deref() else {
                panic!("expected a typed primary failure, got note {note}");
            };
            let Some(InitError::SshReadiness { source, .. }) = primary
                .downcast_ref::<InitError<super::test_doubles::ScriptedVolumeBackendError>>()
            else {
                panic!("expected an SSH readiness failure, got {note}");
            };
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
    let context = build_init_context().expect("the init fixture should build");
    context.backend.delay_wait(Duration::from_secs(320));
    let syncer = Syncer::new(context.sync_config.clone(), context.runner.clone())
        .expect("the sync configuration should validate");
    let orchestrator = InitOrchestrator::new(
        context.backend.clone(),
        syncer,
        context.config_store.clone(),
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("the paused runtime should start");

    let result = runtime.block_on(async {
        orchestrator
            .execute(
                &context.request,
                &ledger_for(&context.request),
                &mriya::Cancellation::never(),
            )
            .await
    });

    match result {
        Err(InitError::AfterVolume { cause, note, .. }) => {
            let Some(primary) = cause.as_deref() else {
                panic!("expected a typed primary failure, got note {note}");
            };
            let Some(InitError::BootstrapTimeout { message }) = primary
                .downcast_ref::<InitError<super::test_doubles::ScriptedVolumeBackendError>>()
            else {
                panic!("expected a bootstrap timeout, got note {note}");
            };
            assert!(
                message.contains("300s"),
                "the diagnostic must name the shared budget: {message}"
            );
        }
        other => panic!("expected a bootstrap timeout, got {other:?}"),
    }
    assert!(
        context.runner.invocations().is_empty(),
        "no probe may run after the bootstrap budget expires"
    );
    let events = context.backend.events();
    assert_eq!(
        events.last(),
        Some(&"cleanup"),
        "the single top-level exit must run ownership-aware cleanup last: {events:?}"
    );
    assert_eq!(
        events.iter().filter(|event| **event == "cleanup").count(),
        1,
        "cleanup must run exactly once: {events:?}"
    );
}
