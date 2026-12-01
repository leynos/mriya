//! Doubles for the paired-comparison behaviour suite.
//!
//! The backend counts lifecycle calls so a scenario can prove one instance is
//! used, and the runner records every command so the schedule's order can be
//! asserted from evidence rather than from the printed headers.

use std::{
    cell::RefCell,
    ffi::OsString,
    net::{IpAddr, Ipv4Addr},
    rc::Rc,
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
    backend::BackendFuture,
    sync::{CommandOutput, CommandRunner, SyncError},
    test_support::CommandInvocation,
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
    /// Whether destroy should fail.
    fail_destroy: bool,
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

    /// Returns the number of create calls.
    pub fn create_calls(&self) -> u32 { self.lock().create_calls }

    /// Returns the number of destroy calls.
    pub fn destroy_calls(&self) -> u32 { self.lock().destroy_calls }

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
            self.lock().create_calls += 1;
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

/// Runner that succeeds unless a workload invocation is scripted to fail.
#[derive(Clone, Debug, Default)]
pub struct RecordingRunner {
    /// Every invocation, in order.
    invocations: Rc<RefCell<Vec<CommandInvocation>>>,
    /// A scripted failure at one workload invocation.
    fail_workload_at: Rc<RefCell<Option<(usize, i32)>>>,
    /// How many workload invocations have been seen.
    workload_count: Rc<RefCell<usize>>,
    /// Payload fragment that identifies the workload invocation.
    workload_marker: Rc<RefCell<Option<String>>>,
    /// Cancellation flag to set when a directory-creation command runs.
    cancel_on_directory: Rc<RefCell<Option<mriya::Cancellation>>>,
}

impl RecordingRunner {
    /// Creates a runner with no scripted failures.
    pub fn new() -> Self { Self::default() }

    /// Marks SSH payloads containing `marker` as workload invocations.
    pub fn mark_workload(&self, marker: &str) {
        *self.workload_marker.borrow_mut() = Some(marker.to_owned());
    }

    /// Makes the `at`-th workload invocation (counting from one) exit `code`.
    pub fn fail_workload_at(&self, at: usize, code: i32) {
        *self.fail_workload_at.borrow_mut() = Some((at, code));
    }

    /// Cancels `cancellation` when a directory-creation command runs.
    pub fn cancel_on_directory(&self, cancellation: mriya::Cancellation) {
        *self.cancel_on_directory.borrow_mut() = Some(cancellation);
    }

    /// Returns every invocation recorded so far.
    pub fn invocations(&self) -> Vec<CommandInvocation> { self.invocations.borrow().clone() }

    /// Returns how many workload invocations ran.
    pub fn workload_count(&self) -> usize { *self.workload_count.borrow() }

    /// Reports whether `args` identify a workload invocation.
    fn is_workload(&self, program: &str, args: &[OsString]) -> bool {
        if program != "ssh" {
            return false;
        }
        let Some(marker) = self.workload_marker.borrow().clone() else {
            return false;
        };
        args.last()
            .is_some_and(|arg| arg.to_string_lossy().contains(&marker))
    }
}

impl CommandRunner for RecordingRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, SyncError> {
        self.invocations.borrow_mut().push(CommandInvocation {
            program: program.to_owned(),
            args: args.to_vec(),
        });

        let creates_directory = args
            .iter()
            .any(|arg| arg.to_string_lossy().contains("mkdir -p"));
        if creates_directory && let Some(cancellation) = self.cancel_on_directory.borrow().as_ref()
        {
            cancellation.cancel();
        }

        if self.is_workload(program, args) {
            let mut count = self.workload_count.borrow_mut();
            *count += 1;
            let position = *count;
            if let Some((at, code)) = *self.fail_workload_at.borrow()
                && position == at
            {
                return Ok(CommandOutput {
                    code: Some(code),
                    stdout: String::new(),
                    stderr: String::new(),
                });
            }
        }

        Ok(CommandOutput {
            code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        })
    }
}
