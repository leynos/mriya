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
pub use process::ProcessCommandRunner;
pub use runner::{DEFAULT_CAPTURE_LIMIT, DeadlineCommandRunner, StreamingCommandRunner};
