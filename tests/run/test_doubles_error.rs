//! Error type for the scripted run backend.

use thiserror::Error;

/// Error variants surfaced by [`ScriptedBackend`], modelling scripted failure
/// points in backend lifecycle operations.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum ScriptedBackendError {
    /// Raised when the scripted backend is instructed to fail teardown.
    #[error("destroy failure")]
    Destroy,
    /// Raised when the scripted backend is instructed to fail readiness.
    #[error("wait failure")]
    Wait,
    /// Raised when the scripted backend is instructed to fail creation.
    #[error("create failure")]
    Create,
    /// Raised if a run test ever asks the backend to create a volume.
    #[error("scripted backend does not create volumes")]
    VolumeUnsupported,
    /// Raised when the scripted backend cannot record its allocation.
    #[error("ownership ledger failure: {0}")]
    Ledger(String),
}
