//! Unit tests for the sync module.
//!
//! The test suite is split across focused submodules to keep individual files
//! below the 400-line guideline while remaining easy to navigate.

mod capture;
mod capture_contract;
mod config;
pub(super) mod fixtures;
#[cfg(unix)]
mod mount_shell;
#[cfg(unix)]
mod raw_until;
mod readiness;
mod remote;
mod remote_checked;
mod remote_release;
mod rsh;
mod rsync;
mod ssh;
mod ssh_config;
mod ssh_config_dynamic;
mod ssh_config_platform;
#[cfg(unix)]
mod ssh_config_support;
mod ssh_home;
mod streaming;
mod streaming_bounds;
mod util;
