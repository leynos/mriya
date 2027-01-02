//! Contract tests for capture-only runner defaults.
//!
//! The built-in streaming runners isolate collection output, but a custom
//! `CommandRunner` that forwards inside `run` must not inherit a silent
//! forwarding default. These tests prove the provided methods refuse instead
//! of executing the command, and that an explicit `run_captured` override
//! satisfies both capture-only forms.

use std::{
    ffi::OsString,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use rstest::rstest;

use super::{
    super::{
        CollectionWorkspaceCommand,
        CommandOutput,
        CommandRunner,
        SyncConfig,
        SyncError,
        Syncer,
    },
    fixtures::{base_config, networking},
};
use crate::backend::InstanceNetworking;

/// A forwarding runner that relies on the capture-only defaults.
struct ForwardingDefaultsRunner {
    /// Number of times `run` was called.
    calls: Arc<Mutex<usize>>,
}

impl ForwardingDefaultsRunner {
    /// Builds a runner that records calls to `run`.
    fn new() -> Self {
        Self {
            calls: Arc::new(Mutex::new(0)),
        }
    }

    /// Returns how many times `run` was called.
    fn calls(&self) -> usize {
        *self
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl CommandRunner for ForwardingDefaultsRunner {
    fn run(&self, _program: &str, _args: &[OsString]) -> Result<CommandOutput, SyncError> {
        *self
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) += 1;
        Ok(CommandOutput {
            code: Some(0),
            ..CommandOutput::default()
        })
    }
}

/// A runner that implements capture-only support but not its bounded variant.
struct CaptureOnlyRunner {
    /// Number of capture-only calls made.
    captured: Arc<Mutex<usize>>,
}

impl CaptureOnlyRunner {
    /// Builds a runner with no calls yet.
    fn new() -> Self {
        Self {
            captured: Arc::new(Mutex::new(0)),
        }
    }

    /// Returns how many capture-only calls were made.
    fn captured(&self) -> usize {
        *self
            .captured
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl CommandRunner for CaptureOnlyRunner {
    fn run(&self, _program: &str, _args: &[OsString]) -> Result<CommandOutput, SyncError> {
        Err(SyncError::CaptureOnlyUnsupported {
            program: String::from("run should not be used"),
        })
    }

    fn run_captured(&self, _program: &str, _args: &[OsString]) -> Result<CommandOutput, SyncError> {
        *self
            .captured
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) += 1;
        Ok(CommandOutput {
            code: Some(0),
            ..CommandOutput::default()
        })
    }
}

/// A runner relying on the capture-only defaults must refuse, not forward.
#[rstest]
fn capture_only_defaults_refuse_runners_that_may_forward() {
    let runner = ForwardingDefaultsRunner::new();
    let args = [OsString::from("arg")];

    let unbounded = runner.run_captured("ssh", &args);
    let bounded = runner.run_captured_until("ssh", &args, Instant::now());

    for result in [unbounded, bounded] {
        let error = result.expect_err("a defaulting runner must not run the command");
        assert!(
            matches!(error, SyncError::CaptureOnlyUnsupported { ref program } if program == "ssh"),
            "unexpected error: {error:?}"
        );
    }
    assert_eq!(runner.calls(), 0, "the command must not have executed");
}

/// Collection through a defaulting runner fails closed without executing.
#[rstest]
fn collection_refuses_a_runner_without_capture_support(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ForwardingDefaultsRunner::new();
    let syncer = Syncer::new(base_config, runner).expect("config should validate");

    let error = syncer
        .run_collection_command_until_with_env(
            &networking,
            &CollectionWorkspaceCommand {
                command: "true",
                deadline: Instant::now() + Duration::from_secs(5),
                root_identity: None,
            },
            &mockable::DefaultEnv,
        )
        .expect_err("collection must refuse a runner without capture support");

    assert!(
        matches!(error, SyncError::CaptureOnlyUnsupported { ref program } if program == "ssh"),
        "unexpected error: {error:?}"
    );
}

/// A runner overriding only `run_captured` satisfies bounded capture-only use.
#[rstest]
fn capture_only_until_delegates_to_run_captured() {
    let runner = CaptureOnlyRunner::new();
    let output = runner
        .run_captured_until("rsync", &[OsString::from("arg")], Instant::now())
        .expect("the override must be used");

    assert_eq!(output.code, Some(0));
    assert_eq!(runner.captured(), 1);
}
