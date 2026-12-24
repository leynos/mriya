//! Failure classification and cleanup for a create that produced a server.
//!
//! A cache attachment failure is either provably harmless (a 4xx rejection)
//! or uncertain (a server error or transport failure). The uncertain case
//! retains the server so a cache that may still be attached is not deleted
//! with it. Keeping these decisions beside the create workflow would exceed
//! its size budget, so they live here.

use super::{
    super::{ScalewayBackend, ScalewayBackendError},
    boot_capture::CreateFailure,
};
use crate::{backend::InstanceHandle, teardown::append_teardown_note};

impl ScalewayBackend {
    /// Decides whether the server may be destroyed after an attachment
    /// failure.
    ///
    /// Only a client error proves the PATCH did not apply: the provider
    /// rejected the request outright. A server error or a transport failure
    /// leaves the outcome unknown — a proxy can report 5xx after the provider
    /// acted, and a timed-out request can still commit after any read-back — so
    /// the server is kept and named in the error instead. Destroying it could
    /// delete the cache the retention exists to protect.
    pub(in crate::scaleway) fn classify_attachment_failure(
        handle: &InstanceHandle,
        cache_volume_id: &str,
        attach_error: ScalewayBackendError,
    ) -> Box<CreateFailure> {
        let rejected = matches!(
            attach_error,
            ScalewayBackendError::VolumeAttachmentFailed { status, .. }
                if (400..500).contains(&status)
        );
        if rejected {
            return Box::new(CreateFailure {
                error: attach_error,
                handle: handle.clone(),
                keep_server: false,
            });
        }

        Box::new(CreateFailure {
            error: ScalewayBackendError::CreateCleanupFailed {
                message: format!(
                    "{attach_error} (the cache volume {cache_volume_id} may be attached; \
                     instance {} in zone {} was left running rather than risk deleting \
                     the cache)",
                    handle.id, handle.zone
                ),
                source: Box::new(attach_error),
            },
            handle: handle.clone(),
            keep_server: true,
        })
    }

    /// Destroys the instance after a failed create and returns the original
    /// error, with the teardown outcome appended only when that also failed.
    ///
    /// The original error is preserved as the source of the combined error, so
    /// a caller can still classify it while the message carries both outcomes.
    ///
    /// For example, a root-volume mismatch whose cleanup succeeded returns the
    /// mismatch unchanged, while one whose cleanup failed appends
    /// `(teardown also failed: ...)`.
    pub(in crate::scaleway) async fn clean_up_after_failed_create(
        &self,
        failure: Box<CreateFailure>,
    ) -> ScalewayBackendError {
        let CreateFailure {
            error,
            handle,
            keep_server,
        } = *failure;
        if keep_server {
            return ScalewayBackendError::CreateCleanupFailed {
                message: format!(
                    "{error} (instance {} in zone {} was left running because the cache \
                     volume may still be attached)",
                    handle.id, handle.zone
                ),
                source: Box::new(error),
            };
        }
        match self.destroy_for_cleanup(&handle).await {
            Ok(()) => error,
            Err(teardown_error) => ScalewayBackendError::CreateCleanupFailed {
                message: append_teardown_note(error.to_string(), Some(&teardown_error)),
                source: Box::new(error),
            },
        }
    }

    /// Deletes the instance without waiting for its disappearance.
    ///
    /// A create that failed part-way has no readiness contract to honour, so
    /// this makes the single delete call rather than the full `destroy`
    /// sequence. The janitor still sweeps anything a failed call leaves.
    async fn destroy_for_cleanup(
        &self,
        handle: &InstanceHandle,
    ) -> Result<(), ScalewayBackendError> {
        self.delete_instance(handle).await
    }
}
