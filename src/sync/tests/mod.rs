//! Unit tests for the sync module.
//!
//! The test suite is split across focused submodules to keep individual files
//! below the 400-line guideline while remaining easy to navigate.

mod arm_command;
mod config;
mod deadline;
pub(super) mod fixtures;
#[cfg(unix)]
mod mount_shell;
#[cfg(unix)]
mod raw_until;
mod readiness;
mod remote;
mod remote_release;
mod remote_source;
mod rsh;
mod rsync;
mod ssh;
mod ssh_home;
mod streaming;
mod streaming_descendants;
mod util;
mod wrapper;
