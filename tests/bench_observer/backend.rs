//! Volume-backend surface of the benchmark observer test double.
//!
//! Keeping the refusal stub in its own module leaves the parent file within the
//! repository's module-size limit while the backend double remains one type.

use mriya::{VolumeBackend, VolumeHandle, VolumeRequest, backend::BackendFuture};

use super::{ScriptedBackend, ScriptedError};

impl VolumeBackend for ScriptedBackend {
    fn device_ref(&self, volume_id: &str) -> mriya::DeviceRef {
        mriya::DeviceRef::new(format!("/dev/disk/by-id/scsi-0SCW_BSSD_{volume_id}"))
    }

    fn create_volume<'a>(
        &'a self,
        _request: &'a VolumeRequest,
        _ledger: &'a mriya::ResourceLedger,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        Box::pin(async { Err(ScriptedError::VolumeUnsupported) })
    }
}
