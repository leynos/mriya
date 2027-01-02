//! Collection integration for the run orchestrator.
//!
//! Collection runs once after the remote stage (pre-hook, workload and
//! post-hook) ends and before teardown, whatever the stage's outcome, unless a
//! signal has already cancelled the run. The report goes to a
//! [`CollectionReporter`]; collection failures are reported there and never
//! become a [`crate::RunError`]. Collection is not run at all when the remote
//! stage never started, such as after a provisioning, readiness, sync, mount
//! or cloud-init failure.

use std::sync::Arc;

use super::RunOrchestrator;
use crate::{
    backend::{Backend, InstanceNetworking},
    collect::{CollectionPolicy, CollectionReport, CollectionRequest, Collector},
    sync::CommandRunner,
    volume::VolumeBackend,
};

/// Receives the report of one finished collection.
///
/// Every method has a no-op default, so an implementation only overrides what
/// it reports.
///
/// # Examples
///
/// ```
/// use mriya::CollectionReporter;
///
/// #[derive(Debug)]
/// struct PrintReporter;
///
/// impl CollectionReporter for PrintReporter {}
/// ```
pub trait CollectionReporter: std::fmt::Debug + Send + Sync {
    /// Reports the outcome of collecting every declared path.
    ///
    /// # Parameters
    /// - `report`: per-path outcomes in declaration order. A failed path is reported here rather
    ///   than returned as an error.
    ///
    /// # Returns
    /// `()`; implementations may inspect the borrowed report but cannot alter
    /// it, and the default implementation has no side effect.
    fn collection_finished(&self, _report: &CollectionReport) {}
}

/// Discards every collection report.
///
/// This is the default for a caller that installs a collection request with no
/// reporter of its own.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopCollectionReporter;

impl CollectionReporter for NoopCollectionReporter {}

/// A collection request paired with its policy and reporter.
pub(super) struct CollectionConfig {
    /// The validated request and prepared destination.
    pub(super) request: CollectionRequest,
    /// Retry and digest-deadline policy for the collection.
    pub(super) policy: CollectionPolicy,
    /// Receives the report once collection finishes.
    pub(super) reporter: Arc<dyn CollectionReporter>,
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Runs collection after the remote stage, when one is configured.
    ///
    /// Collection runs once per run and before teardown, including when the
    /// remote stage failed or exited non-zero, so files a failed or timed-out
    /// workload left behind are still retrieved. The reporter is always called
    /// with the report, and a collection failure is never returned.
    pub(super) fn collect_after_remote_stage(&self, networking: &InstanceNetworking) {
        let Some(collection) = self.collection.as_ref() else {
            return;
        };
        let collector = Collector::new(&self.syncer, networking, &collection.request)
            .with_policy(collection.policy);
        let report = collector.run(self.env.as_ref());
        collection.reporter.collection_finished(&report);
    }
}
