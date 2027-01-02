//! Hook-capture tests for the benchmark observation seam.
//!
//! A pre-workload hook capture that hit the streaming limit must carry its
//! truncation flag onto `ObservedRun`, so a complete-output consumer can
//! reject it instead of parsing a tail as a probe report.

use std::ffi::OsString;

use rstest::rstest;

use super::*;

/// A command runner whose hook and workload calls return distinct outputs.
///
/// The other calls, the readiness probe and rsync, succeed with no output, so
/// only the hook and workload calls carry the chosen output. The hook is
/// identified by its exact remote command, which keeps a mix-up between the
/// hook capture and the workload capture visible.
#[derive(Clone, Debug)]
struct HookOutputRunner {
    /// Program that serves the hook and workload calls.
    program: String,
    /// Exact remote command identifying the pre-workload hook.
    hook_command: String,
    /// Output returned for the hook call.
    hook: CommandOutput,
    /// Output returned for the workload call.
    workload: CommandOutput,
}

impl CommandRunner for HookOutputRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        if program == self.program {
            let remote_command = args.last().and_then(|arg| arg.to_str());
            if remote_command == Some(self.hook_command.as_str()) {
                return Ok(self.hook.clone());
            }
            return Ok(self.workload.clone());
        }
        Ok(CommandOutput {
            code: Some(0),
            ..CommandOutput::default()
        })
    }

    fn run_captured(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.run(program, args)
    }
}

/// A pre-workload hook capture that was truncated is carried on the observed
/// run so a complete-output consumer can reject it, and the workload output
/// stays separate from it.
#[rstest]
fn a_truncated_pre_hook_capture_is_reported_on_the_observed_run(
    fixture: Result<Fixture>,
) -> Result<()> {
    let workspace = fixture?;
    let runner = HookOutputRunner {
        program: workspace.config.ssh_bin.clone(),
        hook_command: String::from("probe"),
        hook: CommandOutput {
            code: Some(0),
            stdout: String::from("tail"),
            stdout_truncated: true,
            ..CommandOutput::default()
        },
        workload: CommandOutput {
            code: Some(0),
            stdout: String::from("workload text"),
            ..CommandOutput::default()
        },
    };
    let syncer = Syncer::new(workspace.config.clone(), runner).context("a syncer")?;
    let orchestrator =
        RunOrchestrator::new(ScriptedBackend::default(), syncer).with_pre_workload_command("probe");

    let runtime = tokio::runtime::Runtime::new().context("a runtime")?;
    let request = request(None)?;
    let observed = runtime
        .block_on(async {
            orchestrator
                .execute_observed(&request, &workspace.source, "cargo test")
                .await
        })
        .map_err(|error| anyhow::anyhow!("a hook that exits 0 should still complete: {error}"))?;

    assert_observed_capture(&observed);
    Ok(())
}

/// Checks the hook capture is marked truncated and kept separate from the
/// workload output.
fn assert_observed_capture(observed: &mriya::ObservedRun) {
    assert_eq!(observed.pre_stdout.as_deref(), Some("tail"));
    assert!(
        observed.pre_stdout_truncated,
        "the truncation flag must reach the complete-output consumer"
    );
    assert_eq!(observed.output.stdout, "workload text");
    assert!(
        !observed.output.stdout_truncated,
        "the workload's own truncation state must not inherit the hook's"
    );
}

#[test]
fn a_hook_that_exits_non_zero_fails_the_run() {
    let fixture = fixture().expect("a fixture");
    // The readiness probe succeeds, rsync succeeds, the pre-workload hook exits
    // 1, and the workload would succeed if it ran.
    let syncer =
        Syncer::new(fixture.config.clone(), ScriptedRunner::new([0, 0, 1, 0])).expect("a syncer");
    let orchestrator =
        RunOrchestrator::new(ScriptedBackend::default(), syncer).with_pre_workload_command("probe");

    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let request = request(None).expect("a valid instance request");
    let result = runtime.block_on(async {
        orchestrator
            .execute(&request, &fixture.source, "cargo test")
            .await
    });
    assert!(
        result.is_err(),
        "a hook that exits non-zero must not be treated as a measurement"
    );
}
