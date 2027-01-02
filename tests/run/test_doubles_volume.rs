//! Volume-backend implementation for the scripted run backend.

use mriya::{ResourceLedger, VolumeBackend, VolumeHandle, VolumeRequest, backend::BackendFuture};

use super::{ScriptedBackend, ScriptedBackendError};

impl VolumeBackend for ScriptedBackend {
    fn device_ref(&self, volume_id: &str) -> mriya::DeviceRef {
        mriya::DeviceRef::new(format!("/dev/disk/by-id/scsi-0SCW_BSSD_{volume_id}"))
    }

    fn create_volume<'a>(
        &'a self,
        _request: &'a VolumeRequest,
        _ledger: &'a ResourceLedger,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        Box::pin(async { Err(ScriptedBackendError::VolumeUnsupported) })
    }
}
