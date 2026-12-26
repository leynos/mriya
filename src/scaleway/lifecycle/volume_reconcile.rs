//! Reconciliation and diagnostics for an ambiguous volume create.
//!
//! A lost create response can leave a billable volume behind. The per-attempt
//! tag identifies only this request's volume, and each listing, deletion or
//! refusal is reported so an operator can reconstruct what reconciliation did.

use super::{
    super::{ScalewayBackend, ScalewayBackendError, types::SbsVolume},
    volume_create_body::is_usable_volume_id,
};
use crate::{
    provisioning::{ReconciliationOutcome, VolumeReconciliation},
    volume::{VolumeHandle, VolumeRequest},
};

impl ScalewayBackend {
    /// Reports one reconciliation observation to the configured reporter.
    fn report_reconciliation(
        &self,
        attempt_tag: &str,
        volume_id: Option<&str>,
        outcome: ReconciliationOutcome,
    ) {
        let Some(reporter) = self.reporter.as_deref() else {
            return;
        };
        reporter.volume_reconciled(&VolumeReconciliation {
            attempt_tag: attempt_tag.to_owned(),
            volume_id: volume_id.map(str::to_owned),
            outcome,
        });
    }

    /// Deletes any volume that a create request with a lost response made.
    ///
    /// The attempt tag is unique to one request, so a listing match cannot be
    /// another run's volume. A failed listing or deletion is reported with the
    /// tag and the volume name, because silently leaving a billable volume is
    /// worse than a noisy error.
    pub(super) async fn reconcile_ambiguous_create(
        &self,
        request: &VolumeRequest,
        attempt_tag: &str,
        cause: String,
    ) -> ScalewayBackendError {
        let zone = &request.zone;
        let message = match self.list_volumes_with_tag(zone, attempt_tag).await {
            Ok(volumes) if volumes.is_empty() => {
                self.report_reconciliation(
                    attempt_tag,
                    None,
                    ReconciliationOutcome::NoTaggedVolume,
                );
                format!(
                    concat!(
                        "{cause}; no volume carrying attempt tag {tag} was visible in zone ",
                        "{zone}, but a create whose response timed out can still be in flight; ",
                        "list volumes tagged {tag} and delete any volume named {name} if it ",
                        "appears"
                    ),
                    cause = cause,
                    tag = attempt_tag,
                    zone = zone,
                    name = request.name,
                )
            }
            Ok(volumes) => {
                let mut notes = Vec::new();
                for volume in volumes {
                    notes.push(
                        self.reconcile_listed_volume(request, attempt_tag, volume)
                            .await,
                    );
                }
                format!("{cause}; reconciliation: {}", notes.join("; "))
            }
            Err(error) => {
                self.report_reconciliation(attempt_tag, None, ReconciliationOutcome::ListingFailed);
                format!(
                    concat!(
                        "{cause}; could not verify whether the volume was created: {error}; ",
                        "list volumes tagged {tag} in zone {zone} and delete any volume ",
                        "named {name} if it exists"
                    ),
                    cause = cause,
                    error = error,
                    tag = attempt_tag,
                    zone = zone,
                    name = request.name,
                )
            }
        };
        ScalewayBackendError::VolumeCreateFailed {
            name: request.name.clone(),
            zone: zone.clone(),
            message,
        }
    }

    /// Deletes one listed volume if the response proves this attempt owns it.
    ///
    /// Returns a note describing the deletion, the refusal, or the failed
    /// deletion. A listed entry without a usable identifier is refused because
    /// a delete request aimed at it would address no volume, or a different
    /// one. The provider filter is the primary guard, but a reply that does not
    /// carry the tag, project and zone this request used is not proof of
    /// ownership, so such a volume is never deleted.
    async fn reconcile_listed_volume(
        &self,
        request: &VolumeRequest,
        attempt_tag: &str,
        volume: SbsVolume,
    ) -> String {
        // A listing entry without a usable identifier cannot be deleted: the
        // delete request would address no volume, or a different one.
        if !is_usable_volume_id(&volume.id) {
            self.report_refusal(attempt_tag, &volume);
            return unusable_volume_refusal(attempt_tag);
        }
        self.report_reconciliation(
            attempt_tag,
            Some(volume.id.as_str()),
            ReconciliationOutcome::ListedTaggedVolume,
        );
        if !volume_is_owned(&volume, request, attempt_tag) {
            self.report_refusal(attempt_tag, &volume);
            return unowned_volume_refusal(&volume, request, attempt_tag);
        }
        self.delete_reconciled_volume(request, attempt_tag, &volume)
            .await
    }

    /// Reports that a listed volume was refused without being deleted.
    fn report_refusal(&self, attempt_tag: &str, volume: &SbsVolume) {
        let reported_id = (!volume.id.trim().is_empty()).then_some(volume.id.as_str());
        self.report_reconciliation(attempt_tag, reported_id, ReconciliationOutcome::Refused);
    }

    /// Deletes a verified owned volume and reports the outcome.
    async fn delete_reconciled_volume(
        &self,
        request: &VolumeRequest,
        attempt_tag: &str,
        volume: &SbsVolume,
    ) -> String {
        let handle = VolumeHandle {
            id: volume.id.clone(),
            zone: request.zone.clone(),
        };
        match self.delete_volume(&handle).await {
            Ok(()) => {
                self.report_reconciliation(
                    attempt_tag,
                    Some(volume.id.as_str()),
                    ReconciliationOutcome::Deleted,
                );
                format!(
                    "deleted volume {} created before the response was lost",
                    volume.id
                )
            }
            Err(error) => {
                self.report_reconciliation(
                    attempt_tag,
                    Some(volume.id.as_str()),
                    ReconciliationOutcome::DeleteFailed,
                );
                delete_failed_message(volume, &error, &request.zone)
            }
        }
    }
}

/// Refusal for a listed entry that has no usable volume identifier.
///
/// The attempt tag is the only identity a provider reply without a usable ID
/// leaves, so it is retained in the diagnostic an operator uses to find the
/// possible allocation.
fn unusable_volume_refusal(attempt_tag: &str) -> String {
    format!(
        concat!(
            "refusing to delete a volume that the provider listed without a usable ",
            "identifier; verify it in the provider console before removing it ",
            "(attempt tag {tag})"
        ),
        tag = attempt_tag,
    )
}

/// Checks that a listing reply proves this attempt created `volume`.
fn volume_is_owned(volume: &SbsVolume, request: &VolumeRequest, attempt_tag: &str) -> bool {
    volume.tags.iter().any(|tag| tag == attempt_tag)
        && volume.project_id.trim() == request.project_id.trim()
        && volume.zone == request.zone
}

/// Refusal for a listed volume that does not carry this attempt's identity.
fn unowned_volume_refusal(
    volume: &SbsVolume,
    request: &VolumeRequest,
    attempt_tag: &str,
) -> String {
    format!(
        concat!(
            "refusing to delete volume {id}: it does not carry attempt tag ",
            "{tag} in project {project} and zone {zone}; verify it in the ",
            "provider console before removing it"
        ),
        id = volume.id,
        tag = attempt_tag,
        project = request.project_id,
        zone = request.zone,
    )
}

/// Message for a volume deletion that failed, with recovery instructions.
fn delete_failed_message(volume: &SbsVolume, error: &ScalewayBackendError, zone: &str) -> String {
    format!(
        concat!(
            "could not delete volume {id}: {error}; ",
            "delete it with `scw block volume delete {id} zone={zone}`"
        ),
        id = volume.id,
        error = error,
        zone = zone,
    )
}
