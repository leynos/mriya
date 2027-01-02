//! Stop classification and cleanup warnings for the controlled readiness gate.

use anyhow::{Result, ensure};
use rstest::rstest;

use super::{
    super::fixtures::{base_config, networking},
    syncer,
};
use crate::{
    backend::InstanceNetworking,
    readiness::AccessReadiness,
    run_control::{RunControl, StopReason},
    sync::{ControlledReadinessFailure, ReadinessCall, SyncConfig, SyncError},
    test_support::ScriptedRunner,
};

/// A cancellation's cleanup warning survives the gate and bootstrap mapping.
#[rstest]
#[tokio::test(start_paused = true)]
async fn a_stopped_readiness_probe_keeps_its_cleanup_warning(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) -> Result<()> {
    let note = String::from(" (descendant may remain alive)");
    let runner = ScriptedRunner::new();
    runner.push_error(SyncError::Cancelled {
        program: String::from("ssh"),
        reason: StopReason::Interrupted,
        stop_note: note.clone(),
    });
    let syncer = syncer(base_config, &runner).map_err(anyhow::Error::msg)?;
    let control = RunControl::new();
    let call = ReadinessCall {
        env: &mockable::DefaultEnv,
        control: Some(&control),
    };

    let Err(error) = syncer
        .wait_for_authenticated_ssh_controlled_with_env(
            &networking,
            AccessReadiness::default(),
            &call,
        )
        .await
    else {
        anyhow::bail!("the stopped probe must not authenticate");
    };

    match error {
        ControlledReadinessFailure::Stopped { reason, stop_note } => {
            ensure!(
                reason == StopReason::Interrupted,
                "unexpected reason: {reason:?}"
            );
            ensure!(
                crate::exit_status::stop_exit_status(reason) == 130,
                "unexpected stop status"
            );
            ensure!(stop_note == note, "unexpected stop note: {stop_note:?}");
        }
        ControlledReadinessFailure::Failure(source) => {
            anyhow::bail!("expected a stopped readiness result, got {source:?}");
        }
    }
    Ok(())
}
