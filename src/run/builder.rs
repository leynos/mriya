//! Construction and configuration of the run orchestrator.

use std::fmt::Display;

use super::{CLOUD_INIT_POLL_INTERVAL, CLOUD_INIT_WAIT_TIMEOUT, RunGate, RunOrchestrator};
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
    B: Backend,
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
            observer: Box::new(NoopObserver),
            pre_workload_command: None,
            post_workload_command: None,
            reporter: None,
            gate: RunGate::default(),
            clock: &crate::provenance::SYSTEM_CLOCK,
        }
    }

    /// Supplies the wall-clock source recorded timestamps come from.
    #[must_use]
    pub fn with_clock(mut self, clock: &'static dyn crate::provenance::Clock) -> Self {
        self.clock = clock;
        self
    }
}
