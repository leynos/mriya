//! Joining the stdout and stderr forwarders of one streaming child.

use std::{thread, time::Instant};

use super::forwarding::{ForwarderWait, join_forwarder};
use crate::sync::SyncError;

/// The two forwarder handles a streaming child produced.
pub(super) struct StreamHandles {
    /// Captures and forwards the child's standard output.
    pub(super) stdout: Option<thread::JoinHandle<Result<String, SyncError>>>,
    /// Captures and forwards the child's standard error.
    pub(super) stderr: Option<thread::JoinHandle<Result<String, SyncError>>>,
}

/// Joins both stream forwarders, keeping each stream's outcome separate.
///
/// Both joins happen even when the child failed: each reports whether output
/// collection had to be detached, and dropping a handle would hide a
/// descendant that still holds the other stream open.
pub(super) fn join_streams(
    program: &str,
    deadline: Option<Instant>,
    scope: Option<u64>,
    handles: StreamHandles,
) -> (Result<String, SyncError>, Result<String, SyncError>) {
    let StreamHandles { stdout, stderr } = handles;
    let joined_stdout = join_forwarder(
        stdout,
        &ForwarderWait {
            program,
            stream_name: "stdout",
            deadline,
            scope,
        },
    );
    let joined_stderr = join_forwarder(
        stderr,
        &ForwarderWait {
            program,
            stream_name: "stderr",
            deadline,
            scope,
        },
    );
    (joined_stdout, joined_stderr)
}
