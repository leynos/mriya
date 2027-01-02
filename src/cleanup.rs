//! Shared cleanup outcome types reported by every backend.
//!
//! Cleanup is ownership-aware: it removes only resources the ledger recorded
//! as owned, verifies each removal, and preserves retained and borrowed
//! resources in a usable detached state. These types carry that outcome back
//! to the orchestrators without tying them to a provider.

use crate::ownership::ResourceRef;

/// A resource that cleanup could not verify removed or preserved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResidualResource {
    /// The resource that remains unverified.
    pub resource: ResourceRef,
    /// Why cleanup could not settle it.
    pub cause: String,
}

impl ResidualResource {
    /// Creates a residual record naming the resource and the cause.
    #[must_use]
    pub fn new(resource: ResourceRef, cause: impl Into<String>) -> Self {
        Self {
            resource,
            cause: cause.into(),
        }
    }
}

/// Successful cleanup outcome.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CleanupReport {
    /// Owned resources whose absence was verified.
    pub removed: Vec<ResourceRef>,
    /// Retained and borrowed resources verified present and detached.
    pub preserved: Vec<ResourceRef>,
    /// Non-fatal problems, such as a journal that could not be rewritten.
    pub warnings: Vec<String>,
}

impl CleanupReport {
    /// Returns the identifiers of every preserved resource.
    ///
    /// The list is exactly the resources in `preserved`; it does not check
    /// whether an identifier is recorded outside the journal. A caller that
    /// removes the journal must first confirm each retained volume's ID is in
    /// configuration, or recovery can no longer name the volume.
    ///
    /// # Returns
    ///
    /// The provider identifiers of the retained and borrowed resources this
    /// cleanup verified, in the order they were verified.
    #[must_use]
    pub fn preserved_ids(&self) -> Vec<&str> {
        self.preserved
            .iter()
            .map(ResourceRef::id)
            .collect::<Vec<_>>()
    }
}

/// The reasons cleanup could not verify the provider's postconditions.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CleanupFailure {
    /// Resources whose state cleanup could not settle.
    pub residual: Vec<ResidualResource>,
    /// Failures that are not attached to one resource, such as a scope that
    /// could not be listed at all.
    pub causes: Vec<String>,
    /// The partial cleanup report gathered before the failure surfaced.
    ///
    /// Verified removals, preserved resources, and warnings remain visible to
    /// callers that report failures alongside successful outcomes, such as the
    /// expiry sweep.
    pub report: CleanupReport,
}

impl CleanupFailure {
    /// Creates an empty failure; callers push residual entries and causes.
    #[must_use]
    pub fn new() -> Self { Self::default() }

    /// Reports whether no residual resource and no cause was collected.
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.residual.is_empty() && self.causes.is_empty() }

    /// Adds a residual resource.
    pub fn add(&mut self, resource: ResourceRef, cause: impl Into<String>) {
        self.residual.push(ResidualResource::new(resource, cause));
    }

    /// Adds a failure that is not attached to one resource.
    pub fn add_cause(&mut self, cause: impl Into<String>) { self.causes.push(cause.into()); }
}

impl std::error::Error for CleanupFailure {}
