//! Request guards that run before any provider call.
//!
//! Each guard refuses a request whose provenance cannot be honoured, so an
//! invalid volume source leaves no volume behind.

use super::{InitError, InitRequest, VolumeIdSource};
use crate::{
    backend::Backend,
    ssh_access::{SshAccessError, check_project_keys},
    sync::{CommandRunner, Syncer},
};

/// Refuses before allocation when the configured SSH access route cannot be
/// confirmed.
///
/// The gate runs after the existing-volume guard and before the cache volume
/// is created, so a refusal leaves no billable resource. In `project-key` mode
/// the backend is asked for the project's enabled key state; `ephemeral` and
/// `external` skip the query. Local prerequisites such as a readable identity
/// file are checked by the CLI preparation before the orchestrator is
/// constructed.
pub(super) async fn refuse_unconfirmed_access<B, R>(
    backend: &B,
    syncer: &Syncer<R>,
    project_id: &str,
) -> Result<(), InitError<B::Error>>
where
    B: Backend,
    B::Error: std::error::Error + 'static,
    R: CommandRunner,
{
    check_project_keys(syncer.ssh_access(), || {
        backend.project_ssh_key_status(project_id)
    })
    .await
    .map_err(|refusal| InitError::SshAccess {
        error: SshAccessError::Refused(refusal),
    })
}

/// Refuses any environment-supplied volume ID, even with `--force`.
pub(super) fn refuse_environment_source<BackendError>(
    request: &InitRequest,
) -> Result<(), InitError<BackendError>>
where
    BackendError: std::error::Error + 'static,
{
    let VolumeIdSource::Environment { variable, value } = request.volume_id_source() else {
        return Ok(());
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(InitError::BlankVolumeIdSource { variable });
    }
    Err(InitError::EnvironmentVolumeIdSource {
        variable,
        value: trimmed.to_owned(),
    })
}

/// Refuses a malformed file source, or a file-backed ID when overwriting was
/// not requested.
///
/// A `File` source promises a configured ID. `InitRequest::new` accepts any
/// source, so a caller can claim one without recording a value; that request is
/// refused whatever `--force` says, because the inconsistency is not a policy
/// choice the flag can settle.
pub(super) fn refuse_file_source<BackendError>(
    request: &InitRequest,
) -> Result<(), InitError<BackendError>>
where
    BackendError: std::error::Error + 'static,
{
    if request.volume_id_source() != &VolumeIdSource::File {
        return Ok(());
    }
    let Some(volume_id) = request.configured_volume_id() else {
        return Err(InitError::FileVolumeIdSourceWithoutId);
    };
    if request.overwrite_existing_volume_id {
        return Ok(());
    }
    Err(InitError::FileVolumeAlreadyConfigured {
        volume_id: volume_id.to_owned(),
    })
}
