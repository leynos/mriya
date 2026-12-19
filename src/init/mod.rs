//! Volume initialization orchestration for `mriya init`.
//!
//! The module is split by responsibility: configuration layering, request
//! construction, guarded orchestration, the typed errors, and the small
//! helpers shared by those pieces.

mod config;
mod config_port;
mod debug;
mod error;
mod format;
mod guards;
mod guest;
mod helpers;
mod orchestrator;
mod recovery;
mod request;
mod rollback;
mod steps;
#[cfg(test)]
mod tests;

pub use config::InitConfig;
pub use config_port::{ConfigWriter, ExpectedPrevious, VolumeConfigError, VolumeConfigOutcome};
pub use error::{InitConfigError, InitError, InitRequestError};
pub use format::FormatFailure;
#[cfg(test)]
pub(crate) use format::format_error;
pub use guest::GuestFormatter;
pub use orchestrator::{InitOrchestrator, InitOutcome};
pub use request::{InitRequest, InitRequestInputs, VolumeIdSource};
