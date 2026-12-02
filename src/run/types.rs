//! The values one run's phases pass between them.
//!
//! Grouped here so the phase sequence takes one argument rather than five, and
//! so a new phase cannot be added without deciding what it needs.

use camino::Utf8Path;

use crate::{
    backend::{InstanceHandle, InstanceNetworking, InstanceRequest},
    sync::RemoteCommandOutput,
};

/// The inputs one run's phases need after readiness is established.
///
/// Grouped so the phase sequence takes one argument rather than five, and so a
/// future phase cannot be added without deciding what it needs.
pub(crate) struct RunPhase<'a> {
    /// The instance the phases act on.
    pub(crate) handle: &'a InstanceHandle,
    /// How to reach it.
    pub(crate) networking: &'a InstanceNetworking,
    /// The request that created it.
    pub(crate) request: &'a InstanceRequest,
    /// The workspace to synchronize.
    pub(crate) source: &'a Utf8Path,
    /// The command to run.
    pub(crate) remote_command: &'a str,
    /// Whether the source is a staged tree that must be sent exactly.
    pub(crate) sync_exact: bool,
}

/// The instance details a volume or provisioning phase needs.
#[derive(Clone, Copy, Debug)]
pub(crate) struct VolumePhase<'a> {
    /// The instance the phase acts on.
    pub(crate) handle: &'a InstanceHandle,
    /// How to reach it.
    pub(crate) networking: &'a InstanceNetworking,
    /// The request that created it.
    pub(crate) request: &'a InstanceRequest,
}

impl<'a> RunPhase<'a> {
    /// Returns the instance details a volume phase needs.
    pub(crate) const fn volume_phase(&self) -> VolumePhase<'a> {
        VolumePhase {
            handle: self.handle,
            networking: self.networking,
            request: self.request,
        }
    }
}

/// The request, source and command one run executes.
#[derive(Clone, Copy, Debug)]
pub struct RunInputs<'a> {
    /// The instance request to submit.
    pub request: &'a InstanceRequest,
    /// The staged or working tree to synchronize.
    pub source: &'a Utf8Path,
    /// The remote command line.
    pub remote_command: &'a str,
    /// Whether `source` is a staged tree whose exact bytes should be sent.
    ///
    /// A recorded caller sets this after staging. An unstaged working tree
    /// keeps the ordinary `.gitignore` filter, so an ignored file is never sent.
    pub staged: bool,
}

/// The result of a run that also ran the optional benchmark probes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservedRun {
    /// The workload's own output, exactly as
    /// [`RunOrchestrator::execute`](crate::RunOrchestrator::execute) returns
    /// it.
    pub output: RemoteCommandOutput,
    /// Standard output of the pre-workload hook, when one was configured.
    pub pre_stdout: Option<String>,
    /// Standard output of the post-workload hook, when one was configured.
    pub post_stdout: Option<String>,
}
