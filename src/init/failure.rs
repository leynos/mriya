//! Construction of the `AfterVolume` error wrapper.
//!
//! `mriya init` can fail after a volume exists but before the run can report a
//! plain volume error, and every such path must keep the typed primary failure
//! reachable from the wrapper's source chain. Both constructors here share the
//! one `AfterVolume` shape, so a caller walking the chain finds the provider or
//! configuration cause rather than only the rendered message.

use super::{InitError, InitErrorKind, InitNote};
use crate::{cleanup::CleanupFailure, ownership::ResourceLedger, volume::VolumeHandle};

/// Wraps `primary` in the volume context `note`.
///
/// The typed primary error is kept as the wrapper's source, so a caller that
/// walks the error chain can still inspect the backend or configuration cause
/// rather than only the rendered message.
pub(super) fn after_volume<BackendError>(
    primary: InitError<BackendError>,
    volume: &VolumeHandle,
    note: InitNote,
    cleanup: Option<CleanupFailure>,
) -> InitError<BackendError>
where
    BackendError: std::error::Error + Send + Sync + 'static,
{
    let kind = primary.kind();
    let context = VolumeContext {
        cause: Box::new(primary),
        kind,
        volume_id: volume.id.clone(),
        zone: volume.zone.clone(),
    };
    context.wrap(note, cleanup)
}

/// The typed cause and identifying details of a failed volume operation.
struct VolumeContext {
    /// The typed failure, kept as the wrapper's source.
    cause: Box<dyn std::error::Error + Send + Sync>,
    /// Which init step failed.
    kind: InitErrorKind,
    /// Volume identifier, or `unknown` before one was recorded.
    volume_id: String,
    /// Zone the allocation was scoped to.
    zone: String,
}

impl VolumeContext {
    /// Wraps the context with the operator-facing `note`.
    fn wrap<BackendError>(
        self,
        note: InitNote,
        cleanup: Option<CleanupFailure>,
    ) -> InitError<BackendError>
    where
        BackendError: std::error::Error + Send + Sync + 'static,
    {
        InitError::AfterVolume {
            primary: self.cause.to_string(),
            kind: self.kind,
            cause: Some(self.cause),
            volume_id: self.volume_id,
            zone: self.zone,
            note: Box::new(note),
            cleanup: cleanup.map(Box::new),
        }
    }
}

/// Wraps a failure that happened before any volume identifier was recorded.
///
/// The typed [`InitError::Volume`] is kept as the wrapper's source, exactly as
/// [`after_volume`] keeps it for a known volume, so a caller walking the error
/// chain still finds the provider cause rather than only the rendered message.
pub(super) fn after_unknown_volume<BackendError>(
    primary: BackendError,
    ledger: &ResourceLedger,
    note: InitNote,
    cleanup: Option<CleanupFailure>,
) -> InitError<BackendError>
where
    BackendError: std::error::Error + Send + Sync + 'static,
{
    let context = VolumeContext {
        cause: Box::new(InitError::Volume(primary)),
        kind: InitErrorKind::Volume,
        volume_id: String::from("unknown"),
        zone: ledger.scope().zone,
    };
    context.wrap(note, cleanup)
}
