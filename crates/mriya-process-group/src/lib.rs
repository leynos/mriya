//! The only process-group IDs mriya will signal, and the signal itself.
//!
//! `kill` reads `-<pgid>` as a signed 32-bit value, so outside an ordinary
//! group ID the argument is unsafe: `-0` signals the caller's own process
//! group, `-1` signals every process the user may signal, and an ID above
//! `i32::MAX` wraps around. On 5 December 2026 a test that passed `u32::MAX`
//! as a placeholder PID to a similar helper ran `kill -KILL -1` and stopped
//! every process the user owned.
//!
//! [`SignallableGroup`]'s field is private to this crate, so
//! [`SignallableGroup::new`], which admits only IDs in `2..=i32::MAX`, is the
//! only way to obtain one. [`send_group_kill`] and [`group_kill_args`] accept
//! nothing else, so a caller that skips the guard does not compile.
//! `tests/ui.rs` pins that with `trybuild`.
//!
//! [`PinnedLeader`] adds a second, race-free route on Linux. The child must
//! have been spawned with a pidfd bound at creation, and [`PinnedLeader::pin`]
//! accepts only that spawn-time pidfd, which the kernel bound to the original
//! child. [`PinnedLeader::kill_group`] and [`PinnedLeader::kill_leader`] then
//! signal the original leader and its process group through the spawn-time
//! pidfd even if another reaper or automatic child reaping has already
//! collected the leader, so a reused numeric PID or process-group ID cannot
//! redirect the signal. Platforms without pidfds, or a child without a
//! spawn-time pidfd, return `None` from [`PinnedLeader::pin`], and callers
//! must refuse the signal with a survivor warning rather than fall back to a
//! numeric ID.
//!
//! ```
//! use mriya_process_group::{SignallableGroup, group_kill_args};
//!
//! assert!(SignallableGroup::new(1).is_none());
//! let group = SignallableGroup::new(4_242).expect("an ordinary group ID");
//! assert_eq!(group_kill_args(group), ["-KILL", "-4242"]);
//! ```

#![cfg_attr(target_os = "linux", feature(linux_pidfd, unix_send_signal))]
#![forbid(unsafe_code)]

use std::{
    io,
    process::{Command, Stdio},
};

mod leader;

pub use leader::PinnedLeader;

/// A process-group ID that `kill -KILL -<id>` confines to that one group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignallableGroup(u32);

impl SignallableGroup {
    /// Admits `pgid` only when it names one ordinary process group.
    ///
    /// ```
    /// use mriya_process_group::SignallableGroup;
    ///
    /// assert_eq!(SignallableGroup::new(2).map(SignallableGroup::get), Some(2));
    /// assert!(SignallableGroup::new(0).is_none());
    /// assert!(SignallableGroup::new(u32::MAX).is_none());
    /// ```
    #[must_use]
    pub fn new(pgid: u32) -> Option<Self> {
        (pgid > 1 && i32::try_from(pgid).is_ok()).then_some(Self(pgid))
    }

    /// The admitted group ID.
    ///
    /// ```
    /// use mriya_process_group::SignallableGroup;
    ///
    /// let group = SignallableGroup::new(7).expect("an ordinary group ID");
    /// assert_eq!(group.get(), 7);
    /// ```
    #[must_use]
    pub const fn get(self) -> u32 { self.0 }
}

/// Builds the arguments [`send_group_kill`] passes to `/bin/kill`.
///
/// Kept pure so a test can pin the exact signal and group syntax without
/// running `kill`.
///
/// ```
/// use mriya_process_group::{SignallableGroup, group_kill_args};
///
/// let group = SignallableGroup::new(2).expect("an ordinary group ID");
/// assert_eq!(group_kill_args(group), ["-KILL", "-2"]);
/// ```
#[must_use]
pub fn group_kill_args(group: SignallableGroup) -> [String; 2] {
    [String::from("-KILL"), format!("-{}", group.get())]
}

/// Runs `kill -KILL -<pgid>`, which stops the whole group, pipe holders
/// included.
///
/// The executable is addressed absolutely so a caller with a restricted
/// `PATH` still stops the group; a direct `libc::kill` is unavailable because
/// the workspace forbids unsafe code. The exit status is ignored: a group that
/// has already gone is not an error here.
///
/// # Errors
///
/// Returns the error from spawning `/bin/kill`, for example when it is
/// missing.
pub fn send_group_kill(group: SignallableGroup) -> io::Result<()> {
    Command::new("/bin/kill")
        .args(group_kill_args(group))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(drop)
}

#[cfg(test)]
mod tests {
    //! These tests never call [`send_group_kill`]: if the guard regressed, a
    //! test that did could itself run `kill -KILL -1`.

    use proptest::prelude::*;
    use rstest::rstest;

    use super::{SignallableGroup, group_kill_args};

    fn admitted(pgid: u32) -> Option<u32> { SignallableGroup::new(pgid).map(SignallableGroup::get) }

    /// Only an ordinary group ID is admitted.
    #[rstest]
    #[case::own_group(0, None)]
    #[case::every_process(1, None)]
    #[case::smallest_ordinary(2, Some(2))]
    #[case::largest_ordinary(2_147_483_647, Some(2_147_483_647))]
    #[case::first_wrapping(2_147_483_648, None)]
    #[case::wraps_to_minus_one(u32::MAX, None)]
    fn only_ordinary_group_ids_are_admitted(#[case] pgid: u32, #[case] expected: Option<u32>) {
        assert_eq!(admitted(pgid), expected);
    }

    /// An admitted group is stopped with `SIGKILL` addressed to the whole group.
    #[test]
    fn the_group_kill_targets_the_group_with_sigkill() {
        let group = SignallableGroup::new(2).expect("2 is an ordinary group ID");

        assert_eq!(group_kill_args(group), ["-KILL", "-2"]);
    }

    proptest! {
        /// Exactly the IDs in `2..=i32::MAX` are admitted, unchanged.
        #[test]
        fn admits_exactly_the_ordinary_range(pgid in any::<u32>()) {
            let is_ordinary = (2..=i32::MAX.unsigned_abs()).contains(&pgid);
            prop_assert_eq!(admitted(pgid), is_ordinary.then_some(pgid));
        }
    }
}
