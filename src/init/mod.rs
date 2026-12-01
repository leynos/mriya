//! Volume initialization orchestration for `mriya init`.
//!
//! The module is split by responsibility: configuration layering, request
//! construction, guarded orchestration, the typed errors, and the small
//! helpers shared by those pieces.

mod config;

mod error;
mod format;
mod helpers;
mod orchestrator;
mod recovery;
mod request;
mod rollback;
mod steps;

pub use config::InitConfig;
pub use error::{InitConfigError, InitError, InitRequestError};
#[cfg(test)]
pub(crate) use format::{FormatFailure, format_error, format_spawn_failure};
pub use orchestrator::{InitOrchestrator, InitOutcome};
pub use request::{InitRequest, InitRequestInputs, VolumeIdSource};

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
/// A `File` source promises a configured ID; `InitRequest::new` accepts any
/// source, so a claimed source without a value is refused whatever `--force`
/// says.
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

#[cfg(test)]
mod tests;
// resolution weave: run 'weave explain src/init/mod.rs' for per-hunk detail, 'weave check' to
// verify your resolution
// resolution weave: run 'weave explain src/init/mod.rs' for per-hunk detail, 'weave check' to
// verify your resolution weave: run 'weave explain src/init/mod.rs' for per-hunk detail, 'weave
// check' to verify your resolution
