//! Structured operator diagnostics emitted at long-running decision points.
//!
//! These values carry only bounded identifiers, statuses, attempt counters and
//! elapsed times. They never carry tokens, credentials or request bodies.

use std::{
    fmt::{self, Display, Formatter},
    time::Duration,
};

/// One completed provider status read while waiting for a volume.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeStatusPoll {
    /// Volume whose status was read.
    pub volume_id: String,
    /// Status the operation is waiting for.
    pub expected: String,
    /// Status the provider reported on this attempt.
    pub observed: String,
    /// One-based attempt number.
    pub attempt: u32,
    /// Time elapsed since the wait began.
    pub elapsed: Duration,
    /// Whether the observed status differs from the preceding attempt.
    pub is_transition: bool,
}

impl Display for VolumeStatusPoll {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "volume status: volume={} expected={} observed={} attempt={} elapsed_ms={} transition={}",
            self.volume_id,
            self.expected,
            self.observed,
            self.attempt,
            self.elapsed.as_millis(),
            self.is_transition
        )
    }
}

/// What a create reconciliation found or did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReconciliationOutcome {
    /// The listing returned no volume carrying the attempt tag.
    NoTaggedVolume,
    /// The listing returned a volume carrying the attempt tag.
    ListedTaggedVolume,
    /// A listed volume carrying the tag was deleted.
    Deleted,
    /// A listed volume was refused because ownership could not be confirmed.
    Refused,
    /// Deleting a listed volume failed.
    DeleteFailed,
    /// The listing itself could not be read.
    ListingFailed,
}

impl ReconciliationOutcome {
    /// Returns the stable operator-facing label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoTaggedVolume => "no-tagged-volume",
            Self::ListedTaggedVolume => "listed-tagged-volume",
            Self::Deleted => "deleted",
            Self::Refused => "refused",
            Self::DeleteFailed => "delete-failed",
            Self::ListingFailed => "listing-failed",
        }
    }
}

/// One reconciliation observation after an ambiguous volume create.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeReconciliation {
    /// Per-attempt tag used to identify volumes from this create.
    pub attempt_tag: String,
    /// Volume identifier when the outcome names one.
    pub volume_id: Option<String>,
    /// What reconciliation found or did.
    pub outcome: ReconciliationOutcome,
}

impl Display for VolumeReconciliation {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "volume reconciliation: attempt_tag={} volume={} outcome={}",
            self.attempt_tag,
            self.volume_id.as_deref().unwrap_or("none"),
            self.outcome.as_str()
        )
    }
}

/// Outcome of one guest cache unmount and the provider teardown that followed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CacheUnmount {
    /// Cache volume that was attached.
    pub volume_id: String,
    /// Guest path that was unmounted.
    pub mount_path: String,
    /// Whether the guest reported a verified unmount with a successful exit.
    pub verified: bool,
    /// Whether provider teardown ran after the unmount attempt.
    pub provider_teardown_followed: bool,
    /// Whether provider teardown succeeded, when it followed.
    pub provider_teardown_succeeded: Option<bool>,
    /// Time spent on the guest unmount.
    pub elapsed: Duration,
}

impl Display for CacheUnmount {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        let teardown = match self.provider_teardown_succeeded {
            Some(true) => "some(true)",
            Some(false) => "some(false)",
            None => "none",
        };
        write!(
            formatter,
            "cache unmount: volume={} mount={} verified={} provider_teardown_followed={} provider_teardown_succeeded={} elapsed_ms={}",
            self.volume_id,
            self.mount_path,
            self.verified,
            self.provider_teardown_followed,
            teardown,
            self.elapsed.as_millis()
        )
    }
}

/// A volume skipped by the janitor because it is configured as retained.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeSkipped {
    /// Volume identifier that was protected from deletion.
    pub volume_id: String,
    /// Why the volume was skipped.
    pub reason: String,
}

impl Display for VolumeSkipped {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "janitor skip: volume={} reason={}",
            self.volume_id, self.reason
        )
    }
}
