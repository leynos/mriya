//! Init module behavioural test suite.
//!
//! This suite aggregates the `mriya init` behavioural tests under
//! `tests/init/`. It collects the BDD scenarios, environment-format checks and
//! shared fixtures for the init command and its config-store integration.

mod bdd_steps;
mod env_format;
mod memory_config_store;
mod reporting;
mod scenarios;
mod shared_readiness_budget;
mod test_doubles;
mod test_helpers;
mod then_steps;
mod volume_guard_tests;
