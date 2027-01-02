//! Shared setup and outcome classification for the live cleanup scenarios.
//!
//! Everything here is about deciding whether a live scenario can run at all
//! and how to report what it observed. The scenario modules own the provider
//! work; keeping the gating, inventory comparison, and error classification in
//! one place is what lets every scenario enforce the same contract.

use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use mockable::{DefaultEnv, Env};
use mriya::{
    AllocationScope,
    Backend,
    CancelHandle,
    CleanupFailure,
    InstanceRequest,
    ResourceInventory,
    RunOutcome,
    ScalewayBackend,
    ScalewayBackendError,
    ScalewayConfig,
    Signal,
    SyncConfig,
    Syncer,
    sync::ProcessCommandRunner,
};
use rstest::fixture;
use tokio::runtime::Runtime;

/// Result of one live orchestrator run.
pub(super) type LiveRunResult = Result<RunOutcome, mriya::RunError<ScalewayBackendError>>;

/// A live run result and the cleanup failure it reported, if any.
pub(super) type CapturedRun = (LiveRunResult, Option<CleanupFailure>);

/// Runtime shared by every live scenario in this binary.
pub(super) static RUNTIME: LazyLock<Result<Runtime, std::io::Error>> = LazyLock::new(Runtime::new);

/// Serializes live scenarios when they share one process.
///
/// nextest runs every test in its own process and the `live-scaleway-cleanup`
/// test group allows only one at a time. `cargo test` instead runs tests as
/// threads of one process, where only this guard stops two project-wide
/// inventory comparisons from overlapping.
static LIVE_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Acquires the guard that serializes the live scenarios.
///
/// The guarded value is `()`, so a poisoned lock carries no broken invariant.
pub(super) fn live_guard() -> MutexGuard<'static, ()> {
    LIVE_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Reports whether the live suite was opted into.
pub(super) fn enabled() -> bool {
    matches!(
        DefaultEnv
            .raw("MRIYA_RUN_SCALEWAY_TESTS")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes"
    )
}

/// Builds a live backend, or the reason it could not be built.
///
/// The disabled opt-in is the only reason a caller may turn into a skip.
#[fixture]
pub(super) fn backend() -> Result<ScalewayBackend, String> {
    if !enabled() {
        return Err(String::from(
            "Scaleway integration tests disabled (set MRIYA_RUN_SCALEWAY_TESTS=1 to enable)",
        ));
    }
    let secret = DefaultEnv
        .raw("SCW_SECRET_KEY")
        .map_err(|error| format!("missing SCW_SECRET_KEY: {error}"))?;
    if secret.trim().is_empty() {
        return Err(String::from("empty SCW_SECRET_KEY"));
    }
    let config = ScalewayConfig::load_without_cli_args()
        .map_err(|error| format!("failed to load config: {error}"))?;
    ScalewayBackend::new(config).map_err(|error| format!("failed to build backend: {error}"))
}

/// Builds a syncer for the configured SSH identity, or the skip reason.
pub(super) fn live_syncer() -> Result<Syncer<ProcessCommandRunner>, String> {
    let identity = DefaultEnv
        .raw("MRIYA_SYNC_SSH_IDENTITY_FILE")
        .map_err(|error| format!("missing MRIYA_SYNC_SSH_IDENTITY_FILE: {error}"))?;
    if identity.trim().is_empty() {
        return Err(String::from("empty MRIYA_SYNC_SSH_IDENTITY_FILE"));
    }
    let sync_config = SyncConfig::load_without_cli_args()
        .map_err(|error| format!("failed to load sync config: {error}"))?;
    Syncer::new(sync_config, ProcessCommandRunner)
        .map_err(|error| format!("syncer init failed: {error}"))
}

/// Runs `future` on the shared test runtime.
pub(super) fn block_on<F, T>(future: F) -> T
where
    F: std::future::Future<Output = T>,
{
    RUNTIME
        .as_ref()
        .expect("the test runtime must start")
        .block_on(future)
}

/// Returns the allocation scope of the configured defaults, or the skip reason.
pub(super) fn scope_of(backend: &ScalewayBackend) -> Result<AllocationScope, String> {
    let request = default_request(backend)?;
    Ok(AllocationScope::new(request.zone, request.project_id))
}

/// Returns the configured default instance request, or the skip reason.
pub(super) fn default_request(backend: &ScalewayBackend) -> Result<InstanceRequest, String> {
    backend
        .default_request()
        .map_err(|error| format!("default request unavailable: {error}"))
}

/// Why a live scenario could not run, or the residue it detected.
///
/// The two are deliberately distinct: an unavailable prerequisite (no opt-in,
/// no credentials, a token without create permission) skips the scenario, while
/// anything the scenario exercised and then failed to clean up fails it.
pub(super) enum LiveOutcome {
    /// The scenario completed and the inventory was restored.
    Passed,
    /// A prerequisite was unavailable, so nothing was exercised.
    Skip(String),
    /// The scenario ran and detected a defect.
    Failed(String),
}

impl LiveOutcome {
    /// Reports a skip or fails the test accordingly.
    pub(super) fn enforce(self, scenario: &str) {
        match self {
            Self::Passed => {}
            Self::Skip(reason) => skip_live!("{scenario}: {reason}"),
            Self::Failed(reason) => panic!("{scenario}: {reason}"),
        }
    }
}

/// Runs `scenario`, then requires the project inventory to be unchanged.
pub(super) fn with_inventory(
    backend: &ScalewayBackend,
    scope: &AllocationScope,
    scenario: impl FnOnce() -> Result<(), LiveOutcome>,
) -> LiveOutcome {
    let before: ResourceInventory = match block_on(backend.inventory(scope)) {
        Ok(before) => before,
        Err(error) => return LiveOutcome::Failed(format!("inventory before the run: {error}")),
    };
    let scenario_result = scenario();
    // The after inventory runs even when the scenario reports a failure: a
    // failed run is exactly when residue is most likely.
    let after = match block_on(backend.inventory(scope)) {
        Ok(after) => after,
        Err(error) => return LiveOutcome::Failed(format!("inventory after the run: {error}")),
    };
    if before.all() != after.all() {
        return LiveOutcome::Failed(format!(
            "cleanup did not restore the project inventory: before {before:?}, after {after:?}"
        ));
    }
    match scenario_result {
        Ok(()) => LiveOutcome::Passed,
        Err(outcome) => outcome,
    }
}

/// Returns why `error` means the live scenario cannot run, if it does.
pub(super) fn permission_reason(error: &ScalewayBackendError) -> Option<LiveOutcome> {
    let denied = error.to_string().contains("permissions_denied")
        || matches!(error, ScalewayBackendError::AccessDenied { .. });
    denied.then(|| LiveOutcome::Skip(format!("permissions denied: {error}")))
}

/// Classifies a backend failure as a skip reason or a scenario failure.
pub(super) fn classify_backend_error(error: &ScalewayBackendError) -> LiveOutcome {
    permission_reason(error)
        .unwrap_or_else(|| LiveOutcome::Failed(format!("backend failure: {error}")))
}

/// Reports whether `error` carries an ownership-aware cleanup outcome.
///
/// The variants are listed explicitly rather than inferred from the rendered
/// text: `Cleanup`, `Teardown`, and a cancellation with a cleanup failure each
/// ran cleanup and may hold residue. A permission-denied message inside any of
/// them would otherwise match the text check and hide that residue behind a
/// skip.
fn carries_cleanup(error: &mriya::RunError<ScalewayBackendError>) -> bool {
    match error {
        mriya::RunError::Cleanup { .. } | mriya::RunError::Teardown { .. } => true,
        mriya::RunError::Cancelled(cancelled) => cancelled.cleanup.is_some(),
        mriya::RunError::Provision(_)
        | mriya::RunError::Wait { .. }
        | mriya::RunError::SshReadiness { .. }
        | mriya::RunError::BootstrapTimeout { .. }
        | mriya::RunError::Provisioning { .. }
        | mriya::RunError::ProvisioningTimeout { .. }
        | mriya::RunError::Sync { .. }
        | mriya::RunError::Mount { .. }
        | mriya::RunError::CacheMount { .. }
        | mriya::RunError::Remote { .. }
        | mriya::RunError::WrapperFailed { .. }
        | mriya::RunError::InvalidCompare { .. }
        | mriya::RunError::InvalidDestination { .. }
        | mriya::RunError::DeadlineUnresolved { .. }
        | mriya::RunError::Interrupted { .. }
        | mriya::RunError::Expired { .. } => false,
    }
}

/// Classifies a run failure as a skip reason, if it reports missing permission.
///
/// Only a permission-only failure skips: a failure that ran cleanup is never a
/// skip, because the scenario ran and may have left billable residue. A
/// teardown failure is the same case as a cleanup failure — cleanup runs after
/// the workload, so a permission-denied message there is the cleanup's, not a
/// missing prerequisite.
pub(super) fn run_permission_reason(result: &LiveRunResult) -> Option<LiveOutcome> {
    match result {
        Err(error)
            if !carries_cleanup(error) && error.to_string().contains("permissions_denied") =>
        {
            Some(LiveOutcome::Skip(format!("permissions denied: {error}")))
        }
        _ => None,
    }
}

/// Combines a cleanup result with the create outcome it precedes.
///
/// Cleanup runs before any create outcome is returned, so its failure must
/// win over a skip or a later failure the create reports. When both fail, both
/// diagnostics survive rather than the first one hiding the second.
pub(super) fn with_cleanup(
    cleanup: Result<(), LiveOutcome>,
    outcome: Result<(), LiveOutcome>,
) -> Result<(), LiveOutcome> {
    match (cleanup, outcome) {
        (Ok(()), result) => result,
        (Err(LiveOutcome::Failed(cleanup_cause)), Ok(())) => {
            Err(LiveOutcome::Failed(cleanup_cause))
        }
        (Err(LiveOutcome::Failed(cleanup_cause)), Err(LiveOutcome::Failed(outcome_cause))) => {
            Err(LiveOutcome::Failed(format!(
                "{cleanup_cause}; the scenario also failed: {outcome_cause}"
            )))
        }
        (Err(LiveOutcome::Failed(cleanup_cause)), Err(LiveOutcome::Skip(reason))) => {
            Err(LiveOutcome::Failed(format!(
                "{cleanup_cause}; the scenario was otherwise skipped: {reason}"
            )))
        }
        // Cleanup never reports a skip, but any other outcome is surfaced
        // unchanged rather than dropped.
        (Err(other), _) => Err(other),
    }
}

/// Cleans up `ledger`, turning a failure into the scenario's outcome.
pub(super) fn expect_cleanup(
    backend: &ScalewayBackend,
    ledger: &mriya::ResourceLedger,
    label: &str,
) -> Result<(), LiveOutcome> {
    block_on(backend.cleanup(ledger))
        .map(|_| ())
        .map_err(|failure| LiveOutcome::Failed(format!("{label} cleanup failed: {failure}")))
}

/// Cancels `handle` after `delay`, returning the cancelling thread.
pub(super) fn cancel_after(
    handle: CancelHandle,
    delay: std::time::Duration,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        handle.cancel(Signal::Interrupt);
    })
}
