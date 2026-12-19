//! Ownership-safe cleanup for a failed init.
//!
//! A rollback deletes only the volume this run created, and only when the
//! cache is known to be detached. A retained server or an unconfirmed detach
//! leaves the volume in place with recovery instructions.

use std::fmt::Display;

use super::{
    error::InitError,
    guest::GuestFormatter,
    orchestrator::InitOrchestrator,
    recovery::recovery_steps,
};
use crate::{
    backend::{Backend, InstanceHandle},
    volume::{VolumeBackend, VolumeHandle},
};

/// What a rollback may have to clean up.
pub(super) struct RollbackTarget<'a> {
    /// Formatter server created by this run, when one exists.
    pub(super) handle: Option<&'a InstanceHandle>,
    /// Whether the cache may still be attached to a retained server.
    pub(super) cache_may_be_attached: bool,
}

impl<B, G, W> InitOrchestrator<B, G, W>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    G: GuestFormatter,
{
    /// Rolls back a provisioning failure.
    ///
    /// A failed rollback inside the backend may have retained a server with
    /// the cache still attached, so the volume must survive and the operator
    /// gets the recovery steps instead.
    pub(super) async fn rollback_provision_failure(
        &self,
        volume: &VolumeHandle,
        source: B::Error,
    ) -> InitError<B::Error> {
        let cache_may_be_attached = B::cache_may_be_attached(&source);
        let error = InitError::Provision(Box::new(source));
        self.rollback(
            volume,
            RollbackTarget {
                handle: None,
                cache_may_be_attached,
            },
            error,
        )
        .await
    }

    /// Removes the owned volume and any formatter server after a failure.
    ///
    /// Only the handle created by this call is touched. A teardown failure
    /// before the destroy stage, or a provisioning failure whose backend
    /// rollback could not confirm a detach, leaves the volume possibly
    /// attached, so the volume is not deleted then: the cleanup text names the
    /// resources and the stop-and-detach steps instead.
    pub(super) async fn rollback(
        &self,
        volume: &VolumeHandle,
        target: RollbackTarget<'_>,
        original: InitError<B::Error>,
    ) -> InitError<B::Error> {
        let RollbackTarget {
            handle,
            cache_may_be_attached,
        } = target;
        let mut cleanup = Vec::new();

        if handle.is_none() && cache_may_be_attached {
            cleanup.push(format!(
                concat!(
                    "volume {} in zone {} may still be attached to a retained server; ",
                    "stop and detach it before deleting it with ",
                    "`scw block volume delete {} zone={}`"
                ),
                volume.id, volume.zone, volume.id, volume.zone
            ));
            return InitError::Rollback {
                original: Box::new(original),
                cleanup: cleanup.join("; "),
            };
        }

        if let Some(formatter) = handle
            && let Err(failure) = self.backend().teardown(formatter, Some(&volume.id)).await
        {
            let stage = failure.stage;
            cleanup.push(format!(
                "tearing down formatter {} failed ({}): {}",
                formatter.id,
                stage.as_str(),
                failure.source
            ));
            cleanup.push(recovery_steps(stage, formatter, volume));
            if stage != crate::volume::TeardownStage::Destroying {
                return InitError::Rollback {
                    original: Box::new(original),
                    cleanup: cleanup.join("; "),
                };
            }
        }

        if let Err(error) = self.backend().delete_volume(volume).await {
            cleanup.push(format!(
                "deleting volume {} in zone {} failed: {error}; delete it with `scw block volume delete {} zone={}`",
                volume.id, volume.zone, volume.id, volume.zone
            ));
        }

        if cleanup.is_empty() {
            original
        } else {
            InitError::Rollback {
                original: Box::new(original),
                cleanup: cleanup.join("; "),
            }
        }
    }
}
