//! Behavioural scenarios for `mriya run`.
//!
//! This integration-test entry point wires the shared fixtures and the
//! `tests/run/` behavioural modules together. It exercises the public `mriya
//! run` workflow through scripted backends and runners.

#[path = "common/operand_source.rs"]
mod operand_source;
#[path = "common/sync_config.rs"]
mod sync_config;
#[path = "common/test_constants.rs"]
mod test_constants;

mod run;
