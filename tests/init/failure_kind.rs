//! Failure-kind classification for init scenarios.

use mriya::InitError;

use super::test_helpers::InitFailureKind;

pub(super) fn map_failure_kind(
    err: &InitError<super::test_doubles::ScriptedVolumeBackendError>,
) -> InitFailureKind {
    match err {
        InitError::Config(_)
        | InitError::ConfigUnconfirmed { .. }
        | InitError::LegacyVolumeConfigured { .. }
        | InitError::EnvironmentVolumeIdSource { .. }
        | InitError::BlankVolumeIdSource { .. }
        | InitError::FileVolumeIdSourceWithoutId
        | InitError::FileVolumeAlreadyConfigured { .. }
        | InitError::ForcedWriteUnsupported => InitFailureKind::Config,
        InitError::Volume(_) | InitError::VolumeLookup { .. } | InitError::VolumeReady { .. } => {
            InitFailureKind::Volume
        }
        InitError::Provision(_) => InitFailureKind::Provision,
        InitError::Wait { .. } | InitError::BootstrapTimeout { .. } => InitFailureKind::Wait,
        InitError::SshReadiness { .. } => InitFailureKind::SshReadiness,
        InitError::FormatDeviceNotFound { .. }
        | InitError::FormatDeviceAmbiguous { .. }
        | InitError::FormatRootDisk { .. }
        | InitError::FormatRootUnknown { .. }
        | InitError::FormatSignaturePresent { .. }
        | InitError::FormatFailed { .. } => InitFailureKind::Format,
        InitError::Detach { .. } => InitFailureKind::Detach,
        InitError::FormatterTeardown { .. } | InitError::TeardownAfterDetach { .. } => {
            InitFailureKind::Teardown
        }
        InitError::Rollback { original, .. } => original
            .downcast_ref::<InitError<super::test_doubles::ScriptedVolumeBackendError>>()
            .map_or(InitFailureKind::Format, map_failure_kind),
    }
}
