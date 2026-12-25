//! Backend double for the paired-comparison behaviour suite.
//!
//! Counts lifecycle calls so a scenario can prove one instance is used and
//! torn down, and lets a scenario script a creation, readiness or teardown
//! failure.

use std::{
    net::{IpAddr, Ipv4Addr},
    sync::{Arc, Mutex},
};

use mriya::{
    Backend,
    BootVolumePlan,
    BootVolumeType,
    CompatibilityDefault,
    InstanceHandle,
    InstanceNetworking,
    InstanceRequest,
    VolumeBackend,
    VolumeHandle,
    VolumeRequest,
    backend::BackendFuture,
};
use thiserror::Error;

/// Backend that records how many instances were created and destroyed.
#[derive(Clone, Debug)]
pub struct CountingBackend {
    /// Mutated lifecycle counters.
    state: Arc<Mutex<Counters>>,
}

/// Mutable counters and failure switches for [`CountingBackend`].
#[derive(Debug, Default)]
struct Counters {
    /// Number of create calls.
    create_calls: u32,
    /// Number of destroy calls.
    destroy_calls: u32,
    /// Number of detach calls.
    detach_calls: u32,
    /// Whether destroy should fail.
    fail_destroy: bool,
    /// Whether create should fail.
    fail_create: bool,
    /// Whether readiness should fail.
    fail_wait: bool,
}

impl CountingBackend {
    /// Creates a backend with zero counters.
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(Counters::default())),
        }
    }

    /// Makes the next teardown fail.
    pub fn fail_on_destroy(&self) { self.lock().fail_destroy = true; }

    /// Makes the next create fail.
    pub fn fail_on_create(&self) { self.lock().fail_create = true; }

    /// Makes the next readiness wait fail.
    pub fn fail_on_wait(&self) { self.lock().fail_wait = true; }

    /// Returns the number of create calls.
    pub fn create_calls(&self) -> u32 { self.lock().create_calls }

    /// Returns the number of destroy calls.
    pub fn destroy_calls(&self) -> u32 { self.lock().destroy_calls }

    /// Returns the number of detach calls.
    pub fn detach_calls(&self) -> u32 { self.lock().detach_calls }

    /// Locks the counters, recovering a poisoned lock rather than panicking.
    fn lock(&self) -> std::sync::MutexGuard<'_, Counters> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Error raised by the counting backend's scripted teardown failure.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum CountingBackendError {
    /// The scenario asked teardown to fail.
    #[error("destroy failure")]
    Destroy,
    /// The scenario asked creation to fail.
    #[error("create failure")]
    Create,
    /// The scenario asked readiness to fail.
    #[error("readiness failure")]
    Wait,
    /// The counting backend does not provision standalone volumes.
    #[error("volume unsupported")]
    VolumeUnsupported,
}

impl Backend for CountingBackend {
    type Error = CountingBackendError;

    fn preflight<'a>(
        &'a self,
        _request: &'a InstanceRequest,
    ) -> BackendFuture<'a, BootVolumePlan, Self::Error> {
        Box::pin(async move {
            Ok(BootVolumePlan::new(
                BootVolumeType::Local,
                20_000_000_000,
                CompatibilityDefault::default(),
            ))
        })
    }

    fn create<'a>(
        &'a self,
        _request: &'a InstanceRequest,
    ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
        Box::pin(async move {
            let mut counters = self.lock();
            counters.create_calls += 1;
            if counters.fail_create {
                return Err(CountingBackendError::Create);
            }
            drop(counters);
            Ok(InstanceHandle {
                id: String::from("srv-compare"),
                zone: String::from("fr-par-1"),
                boot_volume: None,
                provisioned: None,
            })
        })
    }

    fn wait_for_ready<'a>(
        &'a self,
        _handle: &'a InstanceHandle,
    ) -> BackendFuture<'a, InstanceNetworking, Self::Error> {
        Box::pin(async move {
            if self.lock().fail_wait {
                return Err(CountingBackendError::Wait);
            }
            Ok(InstanceNetworking {
                public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                ssh_port: 22,
            })
        })
    }

    fn destroy(&self, _handle: InstanceHandle) -> BackendFuture<'_, (), Self::Error> {
        Box::pin(async move {
            let mut counters = self.lock();
            counters.destroy_calls += 1;
            if counters.fail_destroy {
                return Err(CountingBackendError::Destroy);
            }
            Ok(())
        })
    }
}

impl VolumeBackend for CountingBackend {
    fn create_volume<'a>(
        &'a self,
        _request: &'a VolumeRequest,
    ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
        Box::pin(async { Err(CountingBackendError::VolumeUnsupported) })
    }

    fn detach_volume<'a>(
        &'a self,
        _handle: &'a InstanceHandle,
        _volume_id: &'a str,
    ) -> BackendFuture<'a, (), Self::Error> {
        Box::pin(async move {
            self.lock().detach_calls += 1;
            Ok(())
        })
    }
}
