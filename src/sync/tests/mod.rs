//! Unit tests for the sync module.
//!
//! The test suite is split across focused submodules to keep individual files
//! below the 400-line guideline while remaining easy to navigate.

mod cache_command;
mod cache_guard;
mod config;
pub(super) mod fixtures;
mod guard;
mod guard_echo;
#[cfg(unix)]
mod guard_streaming;
#[cfg(unix)]
mod raw_until;
mod readiness;
mod remote;
mod remote_paths;
mod rsh;
mod rsync;
mod ssh;
mod ssh_home;
mod streaming;
mod util;
