//! The in-memory ledger and cancellation view used by entry points without a
//! durable journal.

use crate::{
    backend::InstanceRequest,
    cancel::Cancellation,
    ownership::{AllocationScope, ResourceLedger},
    run::RunInputs,
    sync::WorkspaceSource,
};

/// The in-memory ledger and cancellation view for an entry point that holds
/// no durable journal.
///
/// The benchmark harness and in-process tests call these entry points, so the
/// ledger lives only for the run. The binary uses
/// [`RunOrchestrator::execute_owned`](crate::RunOrchestrator::execute_owned),
/// which takes the journal-backed ledger that `mriya recover` replays.
pub(super) struct ScratchRun {
    /// The ledger recording every resource the run creates.
    pub(super) ledger: ResourceLedger,
    /// Cancellation view shared with the caller's gate, or one that never
    /// reports cancellation.
    cancellation: Cancellation,
}

impl ScratchRun {
    /// Scopes a fresh in-memory ledger to the request's zone and project.
    pub(super) fn new(request: &InstanceRequest, cancellation: Cancellation) -> Self {
        Self {
            ledger: ResourceLedger::in_memory(AllocationScope::new(
                request.zone.clone(),
                request.project_id.clone(),
            )),
            cancellation,
        }
    }

    /// Borrows the scratch state as the inputs of one run.
    pub(super) const fn inputs<'a>(
        &'a self,
        request: &'a InstanceRequest,
        source: WorkspaceSource<'a>,
        remote_command: &'a str,
    ) -> RunInputs<'a> {
        RunInputs {
            request,
            ledger: &self.ledger,
            source,
            remote_command,
            cancellation: &self.cancellation,
            staged: false,
        }
    }
}
