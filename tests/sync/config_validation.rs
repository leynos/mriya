//! Validation tests for `SyncConfig` covering exit-code propagation.
//! Uses shared fixtures to avoid duplication.

use mriya::sync::Syncer;
use rstest::rstest;

use super::{
    test_doubles::ScriptedRunner,
    test_helpers::{base_sync_config, networking},
};

#[rstest]
fn run_remote_reports_missing_completion_as_transport_failure(
    base_sync_config: mriya::sync::SyncConfig,
    networking: mriya::InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_missing_exit_code();

    let syncer = Syncer::new(base_sync_config, runner).expect("config should be valid");

    let error = syncer
        .run_remote(&networking, "echo ok")
        .expect_err("a missing exit status cannot verify a workload result");

    assert!(
        matches!(error, mriya::sync::SyncError::Transport { .. }),
        "expected a transport failure, got {error:?}"
    );
}
