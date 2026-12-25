//! Behavioural scenarios for `mriya init`.
//!
//! This integration-test entry point wires the shared fixtures and the
//! `tests/init/` behavioural modules together. It exercises the public `mriya
//! init` workflow through scripted backends and environments.

#[path = "common/size_constants.rs"]
mod size_constants;
#[path = "common/sync_config.rs"]
mod sync_config;
#[path = "common/test_constants.rs"]
mod test_constants;

mod init;
