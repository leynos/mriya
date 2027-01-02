//! The orchestrator's borrowed-clock wrapper must forward every clock method.
//!
//! Deadline resolution reads the monotonic clock through [`Clock::now_instant`].
//! A wrapper that forwards only the wall-clock methods silently substitutes the
//! ambient monotonic clock, so a caller's fixed instant would not determine the
//! deadline derived from it.

use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};

use super::{RunOrchestrator, phases_tests::UnusedBackend};
use crate::{
    backend::InstanceRequest,
    provenance::{Clock, ClockError},
    sync::{SyncConfig, Syncer},
    test_support::ScriptedRunner,
};

/// A clock fixed at one monotonic instant, an hour in the past.
struct FixedInstantClock(Instant);

impl Clock for FixedInstantClock {
    fn now_rfc3339(&self) -> String { String::from("2026-01-01T00:00:00Z") }

    fn now_instant(&self) -> Instant { self.0 }

    fn now_unix_seconds(&self) -> Result<u64, ClockError> { Ok(1_000) }
}

/// The fixed clock the orchestrator receives through `with_clock`.
static CLOCK: OnceLock<FixedInstantClock> = OnceLock::new();

/// Returns the fixed clock, initializing it on first use.
fn fixed_clock() -> &'static FixedInstantClock {
    CLOCK.get_or_init(|| {
        FixedInstantClock(
            Instant::now()
                .checked_sub(Duration::from_secs(3_600))
                .expect("an hour in the past"),
        )
    })
}

/// Builds an orchestrator whose clock is the supplied borrowed source.
fn orchestrator_with_clock(
    clock: &'static FixedInstantClock,
) -> RunOrchestrator<UnusedBackend, ScriptedRunner> {
    let config = SyncConfig {
        rsync_bin: String::from("rsync"),
        ssh_bin: String::from("ssh"),
        ssh_user: String::from("ubuntu"),
        remote_path: String::from("/remote/path"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: false,
        create_cache_directories: false,
    };
    let syncer = Syncer::new(config, ScriptedRunner::new()).expect("the syncer should build");
    RunOrchestrator::new(UnusedBackend, syncer).with_clock(clock)
}

/// Builds a request declaring an expiry 600 seconds after the fixed clock.
fn request_with_expiry() -> InstanceRequest {
    InstanceRequest::builder()
        .image_label("ubuntu")
        .instance_type("DEV1-S")
        .zone("fr-par-1")
        .project_id("project")
        .architecture("x86_64")
        .expires_at_unix_seconds(Some(1_600))
        .build()
        .expect("the request should build")
}

#[test]
fn with_clock_forwards_the_injected_monotonic_instant_to_deadlines() {
    let clock = fixed_clock();
    let request = request_with_expiry();

    let deadline = orchestrator_with_clock(clock)
        .resolve_request_deadline(&request)
        .expect("the fixed clock is readable")
        .expect("a declared expiry yields a deadline");

    assert_eq!(
        deadline,
        clock.0 + Duration::from_secs(600),
        "the deadline must be measured from the injected instant, not the ambient clock"
    );
}
