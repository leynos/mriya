//! Core sync types and command runner abstraction.
//!
//! The destination and output values, the runner port, and its process-backed
//! implementations live in separate modules so each remains reviewable on its
//! own.

mod command;
mod destination;
mod process;
mod runner;

#[cfg(test)]
mod forwarding_tests;
#[cfg(test)]
mod tests;

pub use command::CommandRunner;
pub use destination::{CommandOutput, RemoteCommandOutput, SyncDestination};
#[cfg(unix)]
pub(in crate::sync) use process::GROUP_UNREAPED_WARNING;
pub use process::ProcessCommandRunner;
#[cfg(all(test, unix))]
pub(in crate::sync) use process::stop_tree;
pub(in crate::sync) use process::{
    LEADER_IDENTITY_LOST_WARNING,
    StopOutcome,
    kill_tree as process_kill_tree,
};
pub use runner::{DEFAULT_CAPTURE_LIMIT, DeadlineCommandRunner, StreamingCommandRunner};
