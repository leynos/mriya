//! Controlled workload stop through the scripted runner.
//!
//! This case arranges a stop while the workload phase is in progress and
//! proves the orchestrator reaches ownership-aware cleanup once with the
//! recorded stop reason and status.

use std::sync::{Arc, atomic::AtomicUsize};

use mriya::run_control::{RunControl, StopReason};
use rstest::rstest;

use super::{
    controlled_stop::{StopOnCallRunner, run_controlled},
    test_helpers::{RunContextResult, run_context_result},
};

/// A stop during the workload phase leaves the verified output unset and
/// cleans the instance up once.
#[rstest]
fn a_stop_during_the_workload_cleans_up_with_the_stop_status(
    run_context_result: RunContextResult,
) -> anyhow::Result<()> {
    let context = run_context_result?;
    context.runner.push_success();
    let control = RunControl::new();
    let runner = StopOnCallRunner {
        inner: context.runner.clone(),
        control: control.clone(),
        reason: StopReason::Interrupted,
        stop_at: 2,
        calls: Arc::new(AtomicUsize::new(0)),
    };

    let error = match run_controlled(&context, runner, control) {
        Ok(_) => anyhow::bail!("a stopped workload must not complete the run"),
        Err(error) => error,
    };

    anyhow::ensure!(
        error.stop_reason() == Some(StopReason::Interrupted),
        "{error:?}"
    );
    anyhow::ensure!(
        error.exit_code().is_none(),
        "no workload status is verified"
    );
    anyhow::ensure!(context.backend.destroy_calls() == 1);
    anyhow::ensure!(context.backend.cleanup_deadlines().len() == 1);
    Ok(())
}
