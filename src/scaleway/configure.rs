//! Builder and accessor methods for configuring a [`ScalewayBackend`].
//!
//! These methods attach optional collaborators — a production run identity,
//! a shared run control, a lifecycle sink, an HTTP client, and test API base
//! URLs — without changing how the backend provisions or tears down.

use super::{RunIdentity, ScalewayBackend};
use crate::run_control::RunControl;

impl ScalewayBackend {
    /// Installs an explicit production run identity.
    ///
    /// # Parameters
    ///
    /// - `identity`: production run tag and expiry applied to allocations.
    ///
    /// # Returns
    ///
    /// This backend with the identity attached.
    #[must_use]
    pub fn with_run_identity(mut self, identity: RunIdentity) -> Self {
        self.run_identity = Some(identity);
        self
    }

    /// Installs a shared run control for inventory recording and cancellation.
    ///
    /// # Parameters
    ///
    /// - `control`: shared stop, deadline, and inventory state.
    ///
    /// # Returns
    ///
    /// This backend with the control attached.
    #[must_use]
    pub fn with_run_control(mut self, control: RunControl) -> Self {
        self.control = Some(control);
        self
    }

    /// Returns the production run identity, when one is installed.
    ///
    /// # Returns
    ///
    /// The installed identity, or `None` when resources are untagged.
    #[must_use]
    pub const fn run_identity(&self) -> Option<&RunIdentity> { self.run_identity.as_ref() }

    /// Returns the installed run control, when there is one.
    ///
    /// # Returns
    ///
    /// The installed control, or `None` for an uncontrolled backend.
    #[must_use]
    pub const fn run_control(&self) -> Option<&RunControl> { self.control.as_ref() }

    /// Records a provider resource identifier on the shared run control.
    pub(in crate::scaleway) fn record_resource(&self, kind: &str, id: &str) {
        if let Some(control) = self.control.as_ref() {
            control.record_resource(kind, id);
        }
    }

    /// Attaches a benchmark lifecycle sink.
    ///
    /// The sink receives the identifier of every resource this backend creates
    /// and the outcome of every teardown. Nothing reads back from it, so an
    /// attached sink cannot change what the backend does.
    ///
    /// # Parameters
    ///
    /// - `sink`: the shared sink to notify. Cloned backends share it, so every clone reports to the
    ///   same collector.
    ///
    /// # Returns
    ///
    /// This backend with the sink attached.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let sink = Arc::new(RecordingSink::default());
    /// let backend = ScalewayBackend::new(config)?.with_lifecycle_sink(sink);
    /// ```
    #[must_use]
    pub fn with_lifecycle_sink(
        mut self,
        sink: crate::bench::lifecycle::SharedLifecycleSink,
    ) -> Self {
        self.lifecycle_sink = Some(sink);
        self
    }

    /// Replaces the HTTP client used for direct Scaleway API requests.
    ///
    /// # Parameters
    ///
    /// - `client`: the client every later request through this backend uses.
    ///
    /// # Returns
    ///
    /// This backend with the client attached.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let backend = ScalewayBackend::new(config)?.with_http_client(reqwest::Client::new());
    /// ```
    #[must_use]
    pub fn with_http_client(mut self, client: reqwest::Client) -> Self {
        self.http_client = client;
        self
    }

    /// Replaces the Instances and Block Storage API base URLs.
    ///
    /// Intended for tests and compatible endpoints; production leaves the
    /// documented Scaleway defaults in place.
    ///
    /// # Parameters
    ///
    /// - `instance_api_base`: base URL for Instances API requests.
    /// - `block_api_base`: base URL for Block Storage API requests.
    ///
    /// # Returns
    ///
    /// This backend targeting both supplied base URLs.
    #[must_use]
    pub fn with_api_bases(
        mut self,
        instance_api_base: impl Into<String>,
        block_api_base: impl Into<String>,
    ) -> Self {
        self.instance_api_base = instance_api_base.into();
        self.block_api_base = block_api_base.into();
        self
    }
}
