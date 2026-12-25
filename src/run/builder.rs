//! Construction and configuration of the run orchestrator.

use std::{fmt::Display, sync::Arc};

use super::{
    CLOUD_INIT_POLL_INTERVAL,
    CLOUD_INIT_WAIT_TIMEOUT,
    RunGate,
    RunOrchestrator,
    SuppliedRequestDeadline,
};
use crate::{
    backend::Backend,
    bench::observe::NoopObserver,
    sync::{CommandRunner, Syncer},
};

impl<B, R> std::fmt::Debug for RunOrchestrator<B, R>
where
    B: std::fmt::Debug,
    R: CommandRunner + std::fmt::Debug,
{
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RunOrchestrator")
            .field("backend", &self.backend)
            .field("syncer", &self.syncer)
            .field("cloud_init_poll_interval", &self.cloud_init_poll_interval)
            .field("cloud_init_wait_timeout", &self.cloud_init_wait_timeout)
            .finish_non_exhaustive()
    }
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + crate::volume::VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Creates a new orchestrator.
    #[must_use]
    pub fn new(backend: B, syncer: Syncer<R>) -> Self {
        Self {
            backend,
            syncer,
            cloud_init_poll_interval: CLOUD_INIT_POLL_INTERVAL,
            cloud_init_wait_timeout: CLOUD_INIT_WAIT_TIMEOUT,
            access_readiness: crate::readiness::AccessReadiness::default(),
            env: Arc::new(mockable::DefaultEnv),
            observer: Box::new(NoopObserver),
            pre_workload_command: None,
            post_workload_command: None,
            reporter: None,
            gate: RunGate::default(),
            clock: Arc::new(crate::provenance::SystemClock),
            resolved_request_deadline: SuppliedRequestDeadline::Unresolved,
        }
    }

    /// Supplies the request expiry a comparison resolved before it began.
    ///
    /// The CLI resolves the request expiry once, so the deadline it gave the
    /// syncer and the deadline the comparison threads through validation,
    /// readiness, preparation and the schedule are the same `Instant` even if
    /// the wall-clock second changes between construction and validation.
    #[must_use]
    pub const fn with_request_deadline(mut self, deadline: Option<std::time::Instant>) -> Self {
        self.resolved_request_deadline = match deadline {
            Some(instant) => SuppliedRequestDeadline::Resolved(instant),
            None => SuppliedRequestDeadline::ResolvedNone,
        };
        self
    }

    /// Supplies the wall-clock source recorded timestamps come from.
    #[must_use]
    pub fn with_clock(mut self, clock: &'static dyn crate::provenance::Clock) -> Self {
        self.clock = Arc::new(BorrowedClock(clock));
        self
    }

    /// Supplies the wall-clock source as a shared handle.
    ///
    /// The CLI composition root builds one clock and hands the same handle to
    /// the command workflow and the orchestrator, so both record from one
    /// source.
    #[must_use]
    pub fn with_shared_clock(mut self, clock: Arc<dyn crate::provenance::Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Overrides how long the workflow waits for authentication.
    ///
    /// The default budget is 300 seconds, matching the Scaleway backend's TCP
    /// readiness settings; the sync adapter supplies the probe interval. A
    /// shorter budget is primarily useful in tests that need the gate to give
    /// up quickly.
    #[must_use]
    pub const fn with_ssh_readiness_policy(
        mut self,
        readiness: crate::readiness::AccessReadiness,
    ) -> Self {
        self.access_readiness = readiness;
        self
    }

    /// Injects the environment used for `~/` identity expansion.
    ///
    /// Production constructors use `DefaultEnv`; tests and embedding callers
    /// can install a fixed environment so no process-wide `HOME` is read.
    #[must_use]
    pub fn with_env(mut self, env: impl mockable::Env + 'static) -> Self {
        self.env = Arc::new(env);
        self
    }

    /// Injects a shared environment handle.
    ///
    /// The CLI composition root owns one environment and hands the same
    /// handle to the command workflow and the orchestrator.
    #[must_use]
    pub fn with_shared_env(mut self, env: Arc<dyn mockable::Env>) -> Self {
        self.env = env;
        self
    }
}

/// Adapts a `'static` borrowed clock to the orchestrator's shared handle.
///
/// The trait object is `Send + Sync` by the trait's bounds, so the wrapper is
/// too; spelling that out satisfies the shared-handle lint.
struct BorrowedClock(&'static dyn crate::provenance::Clock);

impl std::fmt::Debug for BorrowedClock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("BorrowedClock")
    }
}

impl crate::provenance::Clock for BorrowedClock {
    fn now_rfc3339(&self) -> String { self.0.now_rfc3339() }

    fn now_instant(&self) -> std::time::Instant { self.0.now_instant() }

    fn now_unix_seconds(&self) -> Result<u64, crate::provenance::ClockError> {
        self.0.now_unix_seconds()
    }
}
