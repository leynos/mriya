//! Regression test proving the run orchestrator passes an option-shaped
//! source to rsync as an operand rather than as an option.

use mriya::{
    RunOrchestrator,
    sync::{SyncConfig, Syncer},
    test_support::ScriptedRunner,
};

use super::{test_doubles::ScriptedBackend, test_helpers::request};
use crate::{
    operand_source::{assert_remote_operands_follow_terminator, option_shaped_source},
    sync_config::sync_config,
};

/// `RunOrchestrator::execute` must keep the option-shaped source an operand,
/// return the workload's exit status, and tear the instance down once.
#[test]
fn run_passes_an_option_shaped_source_to_rsync_after_the_terminator() {
    let source = option_shaped_source().expect("the option-shaped fixture should build");
    let runner = ScriptedRunner::new();
    // The authenticated readiness probe authenticates first; then rsync runs
    // and the workload returns 7.
    runner.push_success();
    runner.push_success();
    runner.push_exit_code(7);
    let config = SyncConfig {
        ssh_identity_file: None,
        ..sync_config()
    };
    let syncer = Syncer::new(config, runner.clone()).expect("config should validate");
    let backend = ScriptedBackend::new();
    let orchestrator: RunOrchestrator<ScriptedBackend, ScriptedRunner> =
        RunOrchestrator::new(backend.clone(), syncer);
    let request = request().expect("the base request should build");
    let runtime = tokio::runtime::Runtime::new().expect("the async runtime should start");

    let ledger = mriya::ResourceLedger::in_memory(mriya::AllocationScope::new(
        request.zone.clone(),
        request.project_id.clone(),
    ));
    let cancellation = mriya::Cancellation::never();
    let inputs = mriya::RunInputs {
        request: &request,
        ledger: &ledger,
        source: source.name().into(),
        remote_command: "echo ok",
        cancellation: &cancellation,
        staged: false,
    };
    let output = runtime
        .block_on(orchestrator.execute_inputs(&inputs))
        .expect("the scripted run should succeed");

    assert_eq!(
        output.exit_code,
        Some(7),
        "the workload exit code must be returned"
    );
    assert_eq!(
        backend.destroy_calls(),
        1,
        "the ordinary success path tears down exactly once"
    );
    let invocations = runner.invocations();
    assert_eq!(
        invocations.len(),
        3,
        "probe, sync then workload: {invocations:?}"
    );
    let probe = invocations
        .first()
        .expect("the readiness probe was recorded");
    let rsync = invocations
        .get(1)
        .expect("the rsync invocation was recorded");
    let ssh = invocations.get(2).expect("the ssh invocation was recorded");
    assert_eq!(probe.program, "ssh", "the first call must be the probe");
    assert_eq!(rsync.program, "rsync", "the second call must be rsync");
    assert_eq!(ssh.program, "ssh", "the third call must be ssh");
    assert_remote_operands_follow_terminator(
        &rsync.args,
        source.name(),
        "ubuntu@127.0.0.1:/remote",
    );
}
