//! In-flight provider create state shared with recovery journals.

/// A provider create whose response may still be in flight.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PendingCreate {
    /// A server create request.
    Server,
    /// A volume create request.
    Volume,
}
