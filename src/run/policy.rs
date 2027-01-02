//! Policy-aware builder methods for the run orchestrator.
//!
//! Collection policy is configured through the same builder chain as the rest
//! of the orchestrator. Keeping these methods in their own module lets the
//! main orchestrator file stay focused on construction and execution while the
//! public builder surface remains available on [`RunOrchestrator`].

use std::sync::Arc;

use super::{CollectionReporter, RunOrchestrator, collection};
use crate::{
    backend::Backend,
    collect::{CollectionPolicy, CollectionRequest},
    sync::CommandRunner,
    volume::VolumeBackend,
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Installs artefact collection for this run.
    ///
    /// Collection runs once after the remote stage (pre-hook, workload and
    /// post-hook) ends and before teardown, whether that stage succeeded, exited
    /// non-zero or failed. A run cancelled by a signal skips collection. The
    /// reporter receives the report on every path collection runs, and a
    /// collection failure is never returned as a [`super::RunError`].
    ///
    /// # Parameters
    /// - `request`: the validated paths and prepared local destination.
    /// - `reporter`: receives the report once collection finishes.
    ///
    /// # Returns
    /// The orchestrator with collection configured.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let request = CollectionRequest::new(
    ///     vec![CollectPath::parse("results")?],
    ///     camino::Utf8Path::new("./artefacts"),
    /// )?;
    /// let orchestrator = orchestrator
    ///     .with_collection(request, std::sync::Arc::new(NoopCollectionReporter));
    /// ```
    #[must_use]
    pub fn with_collection(
        self,
        request: CollectionRequest,
        reporter: Arc<dyn CollectionReporter>,
    ) -> Self {
        self.with_collection_policy(
            request,
            crate::collect::CollectionPolicy::default(),
            reporter,
        )
    }

    /// Installs artefact collection with an explicit retry and digest policy.
    ///
    /// # Parameters
    /// - `request`: the validated paths and prepared local destination.
    /// - `policy`: attempt budget, retry delay and guest digest deadline.
    /// - `reporter`: receives the report once collection finishes.
    ///
    /// # Returns
    /// The orchestrator with collection configured.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let policy = CollectionPolicy {
    ///     digest_timeout: std::time::Duration::from_secs(3600),
    ///     ..CollectionPolicy::default()
    /// };
    /// let orchestrator = orchestrator.with_collection_policy(
    ///     request,
    ///     policy,
    ///     std::sync::Arc::new(NoopCollectionReporter),
    /// );
    /// ```
    #[must_use]
    pub fn with_collection_policy(
        mut self,
        request: CollectionRequest,
        policy: crate::collect::CollectionPolicy,
        reporter: Arc<dyn CollectionReporter>,
    ) -> Self {
        self.collection = Some(collection::CollectionConfig {
            request,
            policy,
            reporter,
        });
        self
    }

    /// Returns the configured collection policy, if collection is installed.
    ///
    /// # Returns
    /// The policy installed by [`Self::with_collection`] or
    /// [`Self::with_collection_policy`], or `None` when collection is not
    /// configured.
    #[must_use]
    pub fn collection_policy(&self) -> Option<CollectionPolicy> {
        self.collection.as_ref().map(|collection| collection.policy)
    }
}
