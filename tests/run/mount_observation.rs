//! A tolerated cache-mount failure is reported as an unverified phase.
//!
//! The run continues without the cache, but the observer must be able to see
//! why the restore did not happen: the phase's reason carries the remote
//! status and stderr rather than a bare "mount failed".

use std::sync::{Arc, Mutex};

use mriya::{
    RunOrchestrator,
    bench::{
        observe::{Observation, RunObserver},
        record::PhaseKind,
    },
    sync::Syncer,
};

use super::test_helpers::build_run_context;

/// Observer that keeps the reason from every unverified phase.
#[derive(Default)]
struct UnverifiedObserver {
    /// Reasons recorded so far, with their phase.
    reasons: Mutex<Vec<(PhaseKind, String)>>,
}

impl UnverifiedObserver {
    /// Returns the recorded reasons in call order.
    fn reasons(&self) -> Vec<(PhaseKind, String)> {
        self.reasons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl RunObserver for UnverifiedObserver {
    fn observe(&self, observation: Observation<'_>) {
        if let Observation::PhaseUnverified { phase, reason, .. } = observation {
            self.reasons
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((phase, reason.to_owned()));
        }
    }
}

/// Shares the recording observer with the boxed observer the orchestrator owns.
struct SharedObserver(Arc<UnverifiedObserver>);

impl RunObserver for SharedObserver {
    fn observe(&self, observation: Observation<'_>) { self.0.observe(observation); }
}

#[test]
fn a_tolerated_mount_failure_is_reported_unverified() {
    let context = build_run_context().expect("the run fixture should build");
    // The fixture queues the readiness probe; then the mount fails with a
    // status below 255, and rsync and the workload succeed.
    context
        .runner
        .push_output(Some(32), "", "mount: wrong fs type\n");
    context.runner.push_success();
    context.runner.push_success();
    let mut request = context.request.clone();
    request.volume_id = Some(String::from("vol-cache"));

    let observer = Arc::new(UnverifiedObserver::default());
    let syncer = Syncer::new(context.sync_config.clone(), context.runner.clone())
        .expect("the sync configuration should validate");
    let orchestrator = RunOrchestrator::new(context.backend.clone(), syncer)
        .with_observer(Box::new(SharedObserver(Arc::clone(&observer))));
    let runtime = tokio::runtime::Runtime::new().expect("the async runtime should start");
    runtime
        .block_on(async {
            orchestrator
                .execute(&request, &context.source, "echo ok")
                .await
        })
        .expect("a tolerated mount failure must not fail the run");

    let reasons = observer.reasons();
    let (phase, reason) = reasons
        .first()
        .expect("the cache-restore phase should be unverified");
    assert_eq!(*phase, PhaseKind::CacheRestore);
    for expected in ["32", "mount: wrong fs type"] {
        assert!(
            reason.contains(expected),
            "the unverified reason must carry '{expected}': {reason}"
        );
    }
}
