//! Domain failures produced while formatting a new cache volume.
//!
//! Script construction and report parsing live in the sync adapter. This
//! module maps the adapter's domain-shaped failure onto the typed init error
//! so callers can distinguish a missing device from a root-disk refusal.

use thiserror::Error;

use super::error::InitError;

/// Why formatting failed.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum FormatFailure {
    /// The SSH command could not be started.
    #[error("{message}")]
    Spawn {
        /// Description that names the underlying cause and remedy.
        message: String,
    },
    /// The script ran but produced no usable status, or reported a failed
    /// format with diagnostics.
    #[error("{message}")]
    Protocol {
        /// Description of the missing or failed status.
        message: String,
    },
    /// No guest disk carries the volume's serial.
    #[error("{message}")]
    DeviceNotFound {
        /// Parsed status details.
        message: String,
    },
    /// More than one guest disk carries the volume's serial.
    #[error("{message}")]
    DeviceAmbiguous {
        /// Parsed status details.
        message: String,
    },
    /// The resolved device is the root disk or one of its ancestors.
    #[error("{message}")]
    RootDisk {
        /// Parsed status details.
        message: String,
    },
    /// The guest root device could not be resolved safely.
    #[error("{message}")]
    RootUnknown {
        /// Parsed status details.
        message: String,
    },
    /// The device already carries a filesystem signature.
    #[error("{message}")]
    SignaturePresent {
        /// Parsed status details.
        message: String,
    },
    /// Any other formatting failure.
    #[error("{message}")]
    Failed {
        /// Parsed status details.
        message: String,
    },
}

impl FormatFailure {
    /// Returns the diagnostic carried by this failure.
    ///
    /// # Returns
    ///
    /// A borrowed string slice of the diagnostic stored in the failure.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::Spawn { message }
            | Self::Protocol { message }
            | Self::DeviceNotFound { message }
            | Self::DeviceAmbiguous { message }
            | Self::RootDisk { message }
            | Self::RootUnknown { message }
            | Self::SignaturePresent { message }
            | Self::Failed { message } => message,
        }
    }
}

/// Maps a formatting failure to the matching typed init error.
pub(crate) fn format_error<BackendError: std::error::Error + 'static>(
    volume_id: &str,
    failure: &FormatFailure,
) -> InitError<BackendError> {
    let message = failure.message().to_owned();
    match failure {
        FormatFailure::Spawn { .. }
        | FormatFailure::Protocol { .. }
        | FormatFailure::Failed { .. } => InitError::FormatFailed {
            volume_id: volume_id.to_owned(),
            message,
        },
        FormatFailure::DeviceNotFound { .. } => InitError::FormatDeviceNotFound {
            volume_id: volume_id.to_owned(),
            message,
        },
        FormatFailure::DeviceAmbiguous { .. } => InitError::FormatDeviceAmbiguous {
            volume_id: volume_id.to_owned(),
            message,
        },
        FormatFailure::RootDisk { .. } => InitError::FormatRootDisk {
            volume_id: volume_id.to_owned(),
            message,
        },
        FormatFailure::RootUnknown { .. } => InitError::FormatRootUnknown {
            volume_id: volume_id.to_owned(),
            message,
        },
        FormatFailure::SignaturePresent { .. } => InitError::FormatSignaturePresent {
            volume_id: volume_id.to_owned(),
            message,
        },
    }
}
