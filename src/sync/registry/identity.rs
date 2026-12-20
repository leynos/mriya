//! Fresh identity checks made immediately before a process-group stop.
//!
//! The registry tracks whether it has reaped a leader, but another reaper or
//! automatic child reaping can release the leader's process ID without that
//! flag changing. Signalling then could reach an unrelated process that reused
//! the PID or PGID. On Unix platforms that can wait without reaping, a fresh
//! non-reaping observation proves the leader still reserves its identity, or
//! reports that it no longer does so the signal is refused.

use std::process::Child;

/// Result of a fresh leader-identity check before signalling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LeaderCheck {
    /// The leader is running or remains an unreaped zombie, so its PID and
    /// process-group ID are still reserved.
    Verified,
    /// The leader may already have been reaped, so signalling is unsafe.
    Lost,
}

/// Verifies that `child` still reserves its process ID before a signal.
///
/// Uses `waitid(WNOWAIT)`, which observes an exited child without reaping it.
/// An `ECHILD` or any other failure means the identity cannot be established,
/// so the caller refuses to signal. Platforms without a non-reaping wait keep
/// relying on the registry's own reaped flag and observation state.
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
/// Without a non-reaping wait there is no fresh identity check to make; the
/// registry's reaped and observation flags remain the available guard.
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
pub(super) fn check_leader_identity(_child: &mut Child) -> LeaderCheck { LeaderCheck::Verified }
