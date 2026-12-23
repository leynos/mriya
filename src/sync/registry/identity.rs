//! Fresh identity checks for leader registration and fallback refusal.
//!
//! Linux pidfds pin the original leader so group and direct-child signals
//! remain directed at that process even when another reaper or automatic child
//! reaping collects the leader. Registration opens a pidfd and immediately
//! verifies with `waitid(WNOWAIT)` that the child was still unreaped, so a
//! pidfd opened after an external reap cannot be mistaken for the original
//! leader. Platforms without a non-reaping wait cannot establish that
//! guarantee, so the check reports [`LeaderCheck::Lost`] and signalling is
//! refused with a survivor warning.

use std::process::Child;

use mriya_process_group::PinnedLeader;

/// Result of a fresh leader-identity check before signalling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LeaderCheck {
    /// The leader is running or remains an unreaped zombie, so its PID and
    /// process-group ID are still reserved.
    Verified,
    /// The leader may already have been reaped, so signalling is unsafe.
    Lost,
}

/// Pins `child`'s leader identity and verifies the pin still names it.
///
/// The pidfd is opened first and `waitid(WNOWAIT)` is checked immediately
/// afterwards: if another reaper collected the child before the open, the wait
/// fails and the pin is discarded instead of trusting a PID that may have been
/// reused. Returns `None` on platforms without pidfds or non-reaping waits.
pub(super) fn pin_leader(child: &mut Child) -> Option<PinnedLeader> {
    let pin = PinnedLeader::pin(child)?;
    (check_leader_identity(child) == LeaderCheck::Verified).then_some(pin)
}

/// Verifies that `child` still reserves its process ID before a signal.
///
/// Uses `waitid(WNOWAIT)`, which observes an exited child without reaping it.
/// An `ECHILD` or any other failure means the identity cannot be established,
/// so the caller refuses to signal when no pidfd pins the leader.
#[cfg(all(
    unix,
    not(any(
        target_os = "cygwin",
        target_os = "horizon",
        target_os = "openbsd",
        target_os = "redox",
        target_os = "wasi"
    ))
))]
pub(super) fn check_leader_identity(child: &mut Child) -> LeaderCheck {
    use rustix::{
        io::Errno,
        process::{Pid, WaitId, WaitIdOptions, waitid},
    };

    loop {
        match waitid(
            WaitId::Pid(Pid::from_child(child)),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        ) {
            Ok(_) => return LeaderCheck::Verified,
            Err(Errno::INTR) => {}
            Err(_) => return LeaderCheck::Lost,
        }
    }
}

/// Verifies that `child` still reserves its process ID before a signal.
///
/// Without a non-reaping wait there is no fresh identity check to make, so the
/// identity cannot be established and the caller refuses to signal.
#[cfg(not(all(
    unix,
    not(any(
        target_os = "cygwin",
        target_os = "horizon",
        target_os = "openbsd",
        target_os = "redox",
        target_os = "wasi"
    ))
)))]
pub(super) fn check_leader_identity(_child: &mut Child) -> LeaderCheck { LeaderCheck::Lost }
