//! A scripted runner that cancels the run as the workspace sync starts.

use std::{
    ffi::OsString,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use mriya::{
    CancelHandle,
    Signal,
    sync::{CommandOutput, CommandRunner, SyncError},
    test_support::ScriptedRunner,
};

/// Runner that cancels the run as the workspace sync starts.
///
/// The fixture queues the authenticated readiness probe before each
/// scenario's own remote work, so the second call is the rsync. Cancelling
/// before delegating models a signal that kills the sync child, and the
/// scripted response is the failure the killed process reports.
#[derive(Clone, Debug)]
pub(super) struct SignalKilledSyncRunner {
    /// Scripted outcomes the fixture supplies.
    inner: ScriptedRunner,
    /// Cancellation handle the sync call pulls.
    cancel: CancelHandle,
    /// Number of runner calls observed so far.
    calls: Arc<AtomicUsize>,
}

impl SignalKilledSyncRunner {
    /// Builds a runner that cancels on the second call to model a signal.
    pub(super) fn new(inner: ScriptedRunner, cancel: CancelHandle) -> Self {
        Self {
            inner,
            cancel,
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Runs one command, cancelling on the second call to model a signal.
    fn run_with_cancel(
        &self,
        program: &str,
        args: &[OsString],
    ) -> Result<CommandOutput, SyncError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 1 {
            self.cancel.cancel(Signal::Interrupt);
        }
        self.inner.run(program, args)
    }
}

impl CommandRunner for SignalKilledSyncRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.run_with_cancel(program, args)
    }

    fn run_captured(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.run_with_cancel(program, args)
    }
}
