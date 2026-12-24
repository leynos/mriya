//! Debug rendering for the init orchestrator.
//!
//! The orchestrator holds an injected environment, which has no `Debug`
//! rendering. This implementation reports the configuration surface and omits
//! the environment.

use std::fmt::{Debug, Formatter, Result};

use super::{GuestFormatter, InitOrchestrator};

impl<B, G, W> Debug for InitOrchestrator<B, G, W>
where
    B: Debug,
    G: GuestFormatter + Debug,
    W: Debug,
{
    fn fmt(&self, formatter: &mut Formatter<'_>) -> Result {
        formatter
            .debug_struct("InitOrchestrator")
            .field("backend", &self.backend)
            .field("guest", &self.guest)
            .field("config_writer", &self.config_writer)
            .field("reporter", &self.reporter)
            .field("access_readiness", &self.access_readiness)
            .finish_non_exhaustive()
    }
}
