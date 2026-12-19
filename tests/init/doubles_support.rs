//! Scripted failure modes and state shared by the init backend double.

use mriya::{VolumeState, VolumeStatus};

#[derive(Clone, Copy, Debug)]
pub(super) enum FailureMode {
    CreateVolume,
    VolumeReady,
    Provision,
    Wait,
    Detach,
    Destroy,
    DeleteVolume,
    /// Provisioning fails after the backend may have retained the cache.
    ProvisionRetained,
    /// Boot-plan preflight fails before anything is allocated.
    Preflight,
    /// The legacy lookup fails while the later readiness wait would succeed.
    VolumeLookup,
}

impl FailureMode {
    pub(super) const fn flag(self) -> u16 {
        match self {
            Self::CreateVolume => 0b0000_0001,
            Self::VolumeReady => 0b0000_0010,
            Self::Provision => 0b0000_0100,
            Self::Wait => 0b0000_1000,
            Self::Detach => 0b0001_0000,
            Self::Destroy => 0b0010_0000,
            Self::DeleteVolume => 0b0100_0000,
            Self::ProvisionRetained => 0b1000_0000,
            Self::Preflight => 0b1_0000_0000,
            Self::VolumeLookup => 0b10_0000_0000,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Failures(u16);

impl Failures {
    pub(super) const fn set(&mut self, mode: FailureMode) { self.0 |= mode.flag(); }

    pub(super) const fn contains(self, mode: FailureMode) -> bool { self.0 & mode.flag() != 0 }
}

/// Lifecycle event recorded by the init backend double, in order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LifecycleEvent {
    /// The new volume reached `available`.
    VolumeReady,
    /// A formatter server was created, which attaches the cache.
    InstanceCreated,
    /// The cache volume was detached.
    DetachVolume,
    /// The ordered teardown was attempted.
    Teardown,
    /// The ordered teardown completed, so the formatter is gone.
    TeardownCompleted,
    /// The owned volume was deleted.
    VolumeDeleted,
}

/// Builds the available volume state the doubles report.
pub(super) fn volume_state() -> VolumeState {
    VolumeState {
        id: String::from("vol-123"),
        zone: String::from("test-zone"),
        project_id: String::from("project"),
        status: VolumeStatus::Available,
        volume_type: String::from("sbs_5k"),
        storage_class: Some(String::from("sbs")),
        size_bytes: 10_000_000_000,
        references: Some(Vec::new()),
    }
}
