//! The observed result of a run and the hook capture it is built from.
//!
//! Kept apart from the orchestrator so the shape a caller reads is reviewable
//! on its own, and so the hook capture's truncation flag has one obvious home
//! beside the public fields it feeds.

use crate::sync::RemoteCommandOutput;

/// The result of a run that also ran the optional benchmark probes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservedRun {
    /// The workload's own output, exactly as [`crate::RunOrchestrator::execute`]
    /// returns it.
    pub output: RemoteCommandOutput,
    /// Standard output of the pre-workload hook, when one was configured.
    ///
    /// When `pre_stdout_truncated` is `true`, this is the retained tail of the
    /// hook's standard output rather than the complete stream.
    pub pre_stdout: Option<String>,
    /// Whether the pre-workload hook's standard output exceeded the capture
    /// limit and retained only its tail.
    pub pre_stdout_truncated: bool,
    /// Standard output of the post-workload hook, when one was configured.
    ///
    /// When `post_stdout_truncated` is `true`, this is the retained tail of the
    /// hook's standard output rather than the complete stream.
    pub post_stdout: Option<String>,
    /// Whether the post-workload hook's standard output exceeded the capture
    /// limit and retained only its tail.
    pub post_stdout_truncated: bool,
}

/// Standard output captured from one optional workload hook.
pub(super) struct HookCapture {
    /// Standard output, or its retained tail when truncated.
    pub(super) stdout: String,
    /// Whether standard output exceeded the capture limit.
    pub(super) truncated: bool,
}
