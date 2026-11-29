//! Test support utilities shared across unit and integration tests.
//!
//! The runner, the JSON fixtures and the recording reporter live together
//! because tests combine them; each concern has its own file so a change to
//! one does not have to be read past the other two.

mod json;
mod reporting;
mod runner;

pub use json::{
    json_servers,
    json_volume_attached,
    json_volume_attached_untagged,
    json_volume_reference_without_id,
    json_volume_without_references,
    json_volumes,
};
pub use reporting::{RecordingReporter, ReportEvent, ReportedAllocation};
pub use runner::{CommandInvocation, ScriptedRunner};
