//! Volume initialization orchestration for `mriya init`.
//!
//! The module is split by responsibility: configuration layering, request
//! construction, guarded orchestration, the typed errors, and the small
//! helpers shared by those pieces.

mod config;
mod debug;
mod error;
mod format;
mod guards;
mod helpers;
mod orchestrator;
mod recovery;
mod request;
mod rollback;
mod steps;
#[cfg(test)]
mod tests;

pub use config::InitConfig;
pub use error::{InitConfigError, InitError, InitRequestError};
#[cfg(test)]
pub(crate) use format::{FormatFailure, format_error, format_spawn_failure};
pub use orchestrator::{InitOrchestrator, InitOutcome};
pub use request::{InitRequest, InitRequestInputs, VolumeIdSource};
