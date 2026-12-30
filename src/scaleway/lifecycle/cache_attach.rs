//! Configuring, attaching, and classifying failures for the cache volume.
//!
//! The cache is user data recorded before the attachment request is sent. A
//! timed-out or ambiguous attachment therefore leaves a durable uncertainty
//! marker in the ledger, so cleanup and recovery do not delete the server
//! while the PATCH may still commit.

use super::boot_capture::CreateFailure;
use crate::{
    backend::{InstanceHandle, InstanceRequest},
    ownership::ResourceLedger,
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// Builds the failure for a cache step that leaves the server deletable.
fn cache_failure(handle: &InstanceHandle, error: ScalewayBackendError) -> Box<CreateFailure> {
    Box::new(CreateFailure {
        error,
        handle: handle.clone(),
        keep_server: false,
    })
}

/// Builds the journal failure for a step before the attachment PATCH.
///
/// A failed record or mark leaves the attachment request unsent, so the
/// server stays deletable.
fn cache_journal_failure(
    handle: &InstanceHandle,
    error: impl std::fmt::Display,
) -> Box<CreateFailure> {
    cache_failure(
        handle,
        ScalewayBackendError::Journal {
            message: error.to_string(),
        },
    )
}

/// Builds the failure for a journal step after the attachment may have run.
fn uncertain_cache_failure(
    handle: &InstanceHandle,
    error: impl std::fmt::Display,
) -> Box<CreateFailure> {
    Box::new(CreateFailure {
        error: ScalewayBackendError::Journal {
            message: error.to_string(),
        },
        handle: handle.clone(),
        keep_server: true,
    })
}

impl ScalewayBackend {
    /// Records the configured cache as retained and attaches it to `handle`.
    ///
    /// The cache's storage family is resolved from the provider before
    /// anything is recorded: the root's family is only what the server
    /// requires, not proof of the family that owns the cache. A guessed family
    /// would make cleanup verify the wrong API, so an unprovable or
    /// contradicting family fails before the PATCH.
    ///
    /// The cache is the user's data, so it is recorded before the PATCH: a
    /// crash between attach and success must leave cleanup detaching and
    /// preserving it rather than deleting it with the server. The record uses
    /// the proven family.
    pub(in crate::scaleway) async fn attach_cache_for_request(
        &self,
        request: &InstanceRequest,
        handle: &InstanceHandle,
        ledger: &ResourceLedger,
    ) -> Result<(), Box<CreateFailure>> {
        let Some(cache_volume_id) = request.volume_id.as_deref() else {
            return Ok(());
        };
        let fail = |error: ScalewayBackendError| cache_failure(handle, error);
        let root = handle
            .boot_volume
            .as_ref()
            .map(|record| record.root.clone())
            .ok_or_else(|| {
                fail(ScalewayBackendError::VolumeNotFound {
                    volume_id: String::from("0"),
                    zone: request.zone.clone(),
                })
            })?;
        Self::validate_cache_volume_id(cache_volume_id, &root.id, handle).map_err(fail)?;
        let required_family = super::cache_family::root_family(&root);
        let proven_family = super::cache_family::resolve_cache_family(
            self,
            cache_volume_id,
            &request.zone,
            &request.project_id,
        )
        .await
        .map_err(fail)?;
        super::cache_family::ensure_family_matches(cache_volume_id, required_family, proven_family)
            .map_err(fail)?;
        // A signal or deadline recorded during the family read must not start
        // a new attachment mutation. The caller checks the stop again after
        // this returns and tears down the server.
        if self.work_stopped_reason().is_some() {
            return Ok(());
        }
        let recorded_family = super::records::record_configured_cache(
            cache_volume_id,
            &request.zone,
            proven_family,
            ledger,
        )
        .map_err(|error| cache_journal_failure(handle, error))?;
        super::cache_family::ensure_recorded_family(
            cache_volume_id,
            recorded_family,
            proven_family,
        )
        .map_err(fail)?;
        ledger
            .mark_attachment_uncertain(cache_volume_id)
            .map_err(|error| cache_journal_failure(handle, error))?;
        if let Err(attach_error) = self.attach_volume(handle, cache_volume_id, &root).await {
            let failure = Self::classify_attachment_failure(handle, cache_volume_id, attach_error);
            if !failure.keep_server {
                // A rejected PATCH proves the attachment did not apply; a
                // failure to clear only leaves a conservative marker behind.
                let _cleared = ledger.clear_attachment_uncertain();
            }
            return Err(failure);
        }
        ledger
            .clear_attachment_uncertain()
            .map_err(|error| uncertain_cache_failure(handle, error))
    }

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
}
