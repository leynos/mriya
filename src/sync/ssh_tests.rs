//! Environment injection and error classification at the cache-mount boundary.

use rstest::rstest;

use super::{CacheMountOutcome, Syncer};
use crate::{
    backend::InstanceNetworking,
    sync::{
        SyncConfig,
        tests::fixtures::{base_config, networking},
    },
    test_helpers::mock_env,
    test_support::ScriptedRunner,
};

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
