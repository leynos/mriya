//! The only process-group IDs this crate will signal.
//!
//! `SignallableGroup`'s field is private to this module, so the rest of the
//! crate can obtain one only through [`SignallableGroup::new`], which applies
//! the guard. The signalling code accepts nothing else, so a call that skips
//! the guard does not compile.

/// A process-group ID that `kill -KILL -<id>` confines to that one group.
///
/// `kill` reads its argument as a signed 32-bit value, so the argument is
/// unsafe outside an ordinary group ID: `-0` signals the caller's own process
/// group, `-1` signals every process the user may signal, and an ID above
/// `i32::MAX` wraps around. On 5 December 2026 a test that passed `u32::MAX`
/// as a placeholder PID to a similar helper ran `kill -KILL -1` and stopped
/// every process the user owned. Only IDs in `2..=i32::MAX` are admitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SignallableGroup(u32);

impl SignallableGroup {
    /// Admits `pgid` only when it names one ordinary process group.
    pub(super) fn new(pgid: u32) -> Option<Self> {
        (pgid > 1 && i32::try_from(pgid).is_ok()).then_some(Self(pgid))
    }

    /// The admitted group ID.
    pub(super) const fn get(self) -> u32 { self.0 }
}
