//! Environment injection, error classification and cache-release tracking at
//! the SSH boundary.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use rstest::rstest;

use super::{CacheMountOutcome, Syncer};
use crate::{
    backend::InstanceNetworking,
    run_control::RunControl,
    sync::{
        CacheReleaseCall,
        CommandOutput,
        CommandRunner,
        SyncConfig,
        SyncError,
        TrackedCommand,
        tests::fixtures::{base_config, networking},
    },
    test_helpers::mock_env,
    test_support::ScriptedRunner,
};

/// Runner that records how many calls arrived through the tracked path.
#[derive(Clone, Debug)]
struct TrackingRunner {
    /// Inner runner supplying scripted outcomes.
    inner: ScriptedRunner,
    /// Count of calls routed through `run_until_tracked`.
    tracked_calls: Arc<AtomicUsize>,
}

impl CommandRunner for TrackingRunner {
    fn run(&self, program: &str, args: &[std::ffi::OsString]) -> Result<CommandOutput, SyncError> {
        self.inner.run(program, args)
    }

    fn run_until(
        &self,
        program: &str,
        args: &[std::ffi::OsString],
        deadline: std::time::Instant,
    ) -> Result<CommandOutput, SyncError> {
        self.inner.run_until(program, args, deadline)
    }

    fn run_until_tracked(
        &self,
        call: &TrackedCommand<'_>,
        control: &RunControl,
    ) -> Result<CommandOutput, SyncError> {
        let _counted = self.tracked_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.run_until_tracked(call, control)
    }
}

/// The cache release publishes its child through the tracked runner path so a
/// second signal can terminate the stalled SSH process group.
#[rstest]
fn release_cache_publishes_its_child_when_a_control_is_supplied(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let inner = ScriptedRunner::new();
    inner.push_success();
    let tracked_calls = Arc::new(AtomicUsize::new(0));
    let runner = TrackingRunner {
        inner,
        tracked_calls: Arc::clone(&tracked_calls),
    };
    let syncer = Syncer::new(base_config, runner).expect("config should validate");
    let control = RunControl::new();
    let env = mock_env(&[("HOME", "/home/tester")]);

    syncer
        .release_cache_until(
            &CacheReleaseCall {
                networking: &networking,
                teardown_deadline: None,
                control: Some(&control),
            },
            &env,
        )
        .expect("the scripted release succeeds");

    assert_eq!(
        tracked_calls.load(Ordering::SeqCst),
        1,
        "the release must route through the tracked runner"
    );
}

/// A wait failure that could not stop its group preserves that warning
/// when a stop recorded locally reclassifies the error as cancelled.
#[test]
fn classify_runner_error_preserves_a_wait_stop_note() {
    use super::classify_runner_error;
    use crate::{
        run_control::{RunControl, StopReason},
        sync::SyncError,
    };

    let control = RunControl::new();
    let _recorded = control.request_stop(StopReason::Terminated);
    let error = SyncError::Wait {
        program: String::from("ssh"),
        message: String::from("wait failed"),
        stop_note: String::from(" (descendant may remain alive)"),
    };

    let classified = classify_runner_error(&control, "ssh", error);

    match classified {
        SyncError::Cancelled {
            reason, stop_note, ..
        } => {
            assert_eq!(reason, StopReason::Terminated);
            assert!(
                stop_note.contains("descendant may remain alive"),
                "the group-stop warning must survive classification: {stop_note:?}"
            );
        }
        other => panic!("expected a cancellation, got {other:?}"),
    }
}

/// The mount call expands a `~/` identity through the injected `HOME`.
#[rstest]
fn mount_cache_reads_home_from_the_injected_environment(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let config = SyncConfig {
        ssh_identity_file: Some(String::from("~/.ssh/id_ed25519")),
        ..base_config
    };
    let syncer = Syncer::new(config, runner.clone()).expect("config should validate");
    let env = mock_env(&[("HOME", "/home/tester")]);

    let outcome = syncer
        .mount_cache(&networking, &env)
        .expect("the scripted mount succeeds");

    assert!(matches!(outcome, CacheMountOutcome::Mounted));
    let invocation = runner
        .invocations()
        .into_iter()
        .next()
        .expect("the mount makes one SSH call");
    let command = invocation.command_string();
    assert!(
        command.contains("/home/tester/.ssh/id_ed25519"),
        "the injected HOME must expand the identity: {command}"
    );
}

/// The cache release bounds its SSH call by the earlier of its 60-second
/// release timeout and a supplied teardown deadline; without a teardown
/// deadline the 60-second bound still applies.
#[rstest]
fn release_cache_bounds_its_call_by_the_earlier_deadline(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let inner = ScriptedRunner::new();
    inner.push_success();
    inner.push_success();
    let runner = inner.clone();
    let syncer = Syncer::new(base_config, runner).expect("config should validate");
    let env = mock_env(&[("HOME", "/home/tester")]);
    let teardown_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);

    syncer
        .release_cache_until(
            &CacheReleaseCall {
                networking: &networking,
                teardown_deadline: Some(teardown_deadline),
                control: None,
            },
            &env,
        )
        .expect("the scripted release succeeds");
    syncer
        .release_cache_until(
            &CacheReleaseCall {
                networking: &networking,
                teardown_deadline: None,
                control: None,
            },
            &env,
        )
        .expect("the scripted release succeeds");

    let deadlines = inner.deadlines();
    let first = deadlines.first().copied();
    let default_slot = deadlines.get(1).copied();
    assert_eq!(deadlines.len(), 2, "each release records one deadline");
    assert_eq!(
        first,
        Some(teardown_deadline),
        "a shorter teardown deadline must win over the release timeout"
    );
    let Some(default_bound) = default_slot else {
        panic!("the second release records a deadline");
    };
    let after = std::time::Instant::now();
    assert!(
        default_bound <= after + std::time::Duration::from_secs(60),
        "without a teardown deadline the release timeout still bounds the call"
    );
}
