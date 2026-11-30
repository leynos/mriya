//! Sync module test suite.
//!
//! Aggregates BDD scenarios, configuration validation tests, and test
//! utilities for the rsync synchronization layer.

mod bdd_steps;
mod config_validation;
#[cfg(unix)]
mod rsh_transport;
mod rsync_operands;
mod rsync_simulator;
mod scenarios;
mod test_doubles;
mod test_helpers;
