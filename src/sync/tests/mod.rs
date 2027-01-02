//! Unit tests for the sync module.
//!
//! The test suite is split across focused submodules to keep individual files
//! below the 400-line guideline while remaining easy to navigate.

mod config;
mod controlled_helpers;
mod controlled_sessions;
mod controlled_signal_guard;
mod controlled_signal_waits;
mod controlled_signals;
mod controlled_signals_support;
mod controlled_spawn_thread;
mod controlled_support;
pub(super) mod fixtures;
#[cfg(unix)]
mod mount_shell;
#[cfg(unix)]
mod raw_until;
mod readiness;
mod remote;
mod remote_release;
mod rsh;
mod rsync;
mod ssh;
mod ssh_home;
mod streaming;
mod util;
