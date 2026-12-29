//! Tests for the authenticated SSH readiness gate.
//!
//! The gate is exercised against the production `Syncer` and the shared
//! scripted runner, so the assertions describe the real argument list, retry
//! order and diagnostics rather than a fake gate's idea of them.

mod deadline;
mod gate_stop;
mod retries;

use std::time::Duration;

use super::super::*;
use crate::test_support::ScriptedRunner;

/// A short policy keeps a timeout scenario fast while still retrying.
const SHORT_POLICY: SshReadinessPolicy =
    SshReadinessPolicy::new(Duration::from_millis(1), Duration::from_millis(100));

/// Builds a syncer over `runner` with `config`.
///
/// Configuration validation is fallible, so the helper propagates the error
/// rather than panicking: each calling test body unwraps, where a failure is
/// that test's verdict and carries its own line.
fn syncer(
    config: SyncConfig,
    runner: &ScriptedRunner,
) -> Result<Syncer<ScriptedRunner>, SyncError> {
    Syncer::new(config, runner.clone())
}
