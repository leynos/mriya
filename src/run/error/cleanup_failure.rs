//! The structured failure reported when ownership-aware cleanup cannot verify
//! its postconditions.
//!
//! The type keeps the primary error, the completed remote output, and the typed
//! cleanup failure together so the CLI can render one message naming all three.
//! Recovery instructions stay typed: the type records *that* a journal remains
//! or *that* a second signal interrupted cleanup; the presentation layer
//! renders the operator-facing wording.

use super::{RunError, RunWarning};
use crate::{
    cancel::Signal,
    cleanup::CleanupFailure,
    ownership::RecoveryHint,
    sync::RemoteCommandOutput,
};

/// Everything known when cleanup could not verify its postconditions.
#[derive(Debug)]
pub struct RunCleanupFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// The failure that triggered cleanup, when there was one.
    pub primary: Option<Box<RunError<BackendError>>>,
    /// Output of a remote command that completed before cleanup ran.
    pub output: Option<RemoteCommandOutput>,
    /// Typed cleanup failure, absent when a second signal interrupted cleanup.
    pub cleanup: Option<CleanupFailure>,
    /// Whether cleanup verified every postcondition.
    ///
    /// A failure that merely carries notes — a signal during cleanup, or a
    /// journal that could not be removed — has verified cleanup, and the
    /// message must not call it incomplete.
    pub cleanup_verified: bool,
    /// Typed reason recovery is needed, when a journal remains to replay.
    ///
    /// The variant carries data rather than wording; the CLI renders it.
    pub recovery: Option<RecoveryHint>,
    /// Whether a second signal stopped cleanup early.
    pub interrupted: bool,
    /// A signal that arrived while cleanup was running.
    pub signal: Option<Signal>,
    /// Non-fatal notes gathered before and during cleanup.
    pub warnings: Vec<RunWarning>,
}

impl<BackendError> std::error::Error for RunCleanupFailure<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Returns the typed cleanup error first, or the primary failure when
    /// cleanup reported no typed error.
    ///
    /// A cleanup that verified every postcondition but still carries notes
    /// has no cleanup error to hand back, yet its primary failure is the
    /// reason the run stopped and must stay reachable through the source
    /// chain rather than only through `Display`.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cleanup
            .as_ref()
            .map(|error| error as &(dyn std::error::Error + 'static))
            .or_else(|| {
                self.primary
                    .as_deref()
                    .map(|error| error as &(dyn std::error::Error + 'static))
            })
    }
}
