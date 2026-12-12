//! In-flight provider create state shared with recovery journals.

use serde::{Deserialize, Serialize};

/// A provider create whose response may still be in flight.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PendingCreate {
    /// A server create request.
    Server,
    /// A volume create request.
    Volume,
}
