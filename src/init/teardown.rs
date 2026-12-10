//! Teardown policy for the init helper instance.
//!
//! The helper exists only to format the new cache volume, so its lifetime ends
//! as soon as the volume is detached. The policy still distinguishes a failed
//! work closure from a completed one: after readiness failed, a detach that
//! cannot be confirmed retains the helper, because deleting it could delete the
//! attached volume; after formatting succeeded, init still attempts to destroy
//! the helper even when the detach fails, and that attempt can fail, which is
//! the behaviour `mriya init` already had.

use std::fmt;

use thiserror::Error;

use super::{InitError, InitOrchestrator};
use crate::{
    backend::{Backend, InstanceHandle},
    provisioned::TeardownCause,
    sync::CommandRunner,
    teardown::append_teardown_note,
    volume::VolumeBackend,
};

/// Why one init helper's teardown did not confirm the instance is gone.
#[derive(Debug, Error)]
pub(super) enum InitTeardownError<BackendError> {
    /// A detach failed after a work failure; the helper was retained.
    #[error("{message}")]
    Retained {
        /// Human-readable retention note.
        message: String,
        /// Provider-specific detach error.
        #[source]
        source: BackendError,
    },
    /// A detach failed after formatting; init still attempted to destroy the
    /// helper.
    #[error("{message}")]
    Detach {
        /// Human-readable detach note, including any destroy failure.
        message: String,
        /// Provider-specific detach error.
        #[source]
        source: BackendError,
    },
    /// The helper could not be destroyed.
    #[error(transparent)]
    Destroy(BackendError),
}

impl<BackendError> InitTeardownError<BackendError>
where
    BackendError: std::error::Error + 'static,
{
    /// Maps a teardown-only failure onto the init error vocabulary.
    ///
    /// A retained helper means a detach failed, which is the same condition
    /// `InitError::Detach` describes; a failed destroy is
    /// `InitError::Teardown`.
    pub(super) fn into_init_error(self) -> InitError<BackendError> {
        match self {
            Self::Retained { message, source } | Self::Detach { message, source } => {
                InitError::Detach { message, source }
            }
            Self::Destroy(source) => InitError::Teardown(source),
        }
    }
}

impl<B, R, W> InitOrchestrator<B, R, W>
where
    B: Backend + VolumeBackend,
    B::Error: fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Applies the teardown policy for the outcome the scope resolved.
    pub(super) async fn tear_down(
        &self,
        handle: InstanceHandle,
        cause: TeardownCause,
        volume_id: &str,
    ) -> Result<(), InitTeardownError<B::Error>> {
        match cause {
            TeardownCause::WorkFailed => self.tear_down_failed_work(handle, volume_id).await,
            TeardownCause::WorkSucceeded => self.tear_down_completed_work(handle, volume_id).await,
        }
    }

    /// Detaches and destroys after the work closure failed.
    ///
    /// A failed detach retains the helper rather than risking the volume. The
    /// note reaches the primary error through the scope's shared teardown note.
    async fn tear_down_failed_work(
        &self,
        handle: InstanceHandle,
        volume_id: &str,
    ) -> Result<(), InitTeardownError<B::Error>> {
        if let Err(detach) = self.backend.detach_volume(&handle, volume_id).await {
            let note = crate::bootstrap::detach_failure_note(&detach);
            return Err(InitTeardownError::Retained {
                message: note.trim_start().to_owned(),
                source: detach,
            });
        }
        self.backend
            .destroy(handle)
            .await
            .map_err(InitTeardownError::Destroy)
    }

    /// Detaches and destroys after formatting succeeded.
    ///
    /// Init attempts to destroy the helper even when the detach fails, so the
    /// command does not normally leave a billable formatter behind on the path
    /// where no volume could be in use. The attempt can fail, leaving the
    /// helper billable, and the provider may delete the attached volume. A
    /// destroy failure is folded into the detach message so the operator sees
    /// both outcomes.
    async fn tear_down_completed_work(
        &self,
        handle: InstanceHandle,
        volume_id: &str,
    ) -> Result<(), InitTeardownError<B::Error>> {
        match self.backend.detach_volume(&handle, volume_id).await {
            Ok(()) => self
                .backend
                .destroy(handle)
                .await
                .map_err(InitTeardownError::Destroy),
            Err(detach) => {
                let destroyed = self.backend.destroy(handle).await;
                let message = append_teardown_note(detach.to_string(), destroyed.as_ref().err());
                Err(InitTeardownError::Detach {
                    message,
                    source: detach,
                })
            }
        }
    }
}
