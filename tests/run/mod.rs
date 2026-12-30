//! Run module behavioural test suite.

mod auth_steps;
mod bdd_steps;
mod cache_steps;
mod default_readiness;
mod env_identity;
mod errors;
mod invocation_classifier_tests;
mod invocation_steps;
mod mount_observation;

mod cleanup_signal;
mod controlled_cloud_init;
mod controlled_stop;
mod owned_execution;
mod reporting;
mod rsync_operands;
mod scenarios;
mod shared_readiness_budget;
mod stop_on_ready;
mod teardown_detach;
mod teardown_steps;
mod test_doubles;
mod test_helpers;
mod transport_classification;
