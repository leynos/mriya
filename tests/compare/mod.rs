//! Behavioural test suite for paired comparisons.

mod arm_sources;
mod arm_targets;
mod backend_double;
mod bdd_steps;
mod deadline_support;
mod destination_safety;
mod failure_steps;
mod guest_markers;
mod manifest_steps;
#[cfg(unix)]
mod real_rsync_destination;
mod scenarios;
mod scripted_replies;
mod test_doubles;
mod test_helpers;
mod wrapper_steps;
