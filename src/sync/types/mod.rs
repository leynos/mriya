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
mod tests;

pub use command::CommandRunner;
pub use destination::{CommandOutput, RemoteCommandOutput, SyncDestination};
pub use process::ProcessCommandRunner;
pub(in crate::sync) use process::{
    kill_group_of_reaped_leader as process_kill_group,
    kill_tree as process_kill_tree,
};
#[cfg(all(test, unix))]
pub(in crate::sync) use process::{stop_surviving_group, stop_tree};
pub use runner::{DeadlineCommandRunner, StreamingCommandRunner};
