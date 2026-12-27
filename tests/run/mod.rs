//! Run module behavioural test suite.
//!
//! This suite aggregates the run and recorded-run behavioural tests under
//! `tests/run/`. It brings together the BDD scenarios, step definitions and
//! shared fixtures that exercise `mriya run` through the public run API.

mod auth_steps;
mod bdd_steps;
mod cache_steps;
mod default_readiness;
mod destination_safety;
mod env_identity;
mod errors;
mod invocation_classifier_tests;
mod invocation_steps;
mod manifest_steps;
mod mount_observation;
mod readiness_deadline;

mod cleanup_signal;
mod owned_execution;
mod owned_teardown;
mod reporting;
mod rsync_operands;
mod scenarios;
mod shared_readiness_budget;
mod teardown_detach;
mod teardown_steps;
mod test_doubles;
mod test_helpers;
