//! A pinned leader identity for signalling a process group safely.
//!
//! A numeric PID or process-group ID can be reused once the original leader
//! has been reaped by another reaper or by automatic child reaping. Linux
//! pidfds avoid that lookup: a pidfd created at spawn with `CLONE_PIDFD` names
//! the original process for its whole life. Both signalling paths use that
//! spawn-time pidfd, so neither a reused PID nor a reused process-group ID can
//! redirect them.
//!
//! [`PinnedLeader::pin`] accepts only a child whose spawn-time pidfd is
//! available and keeps a clone of it for non-reaping exit observation and
//! direct-child signalling. [`PinnedLeader::kill_group`] sends the
//! process-group signal through the same spawn-time pidfd by calling the
//! pinned child's `send_process_group_signal`. If the spawn-time pidfd is
//! unavailable, [`PinnedLeader::pin`] returns `None` and callers must refuse
//! the signal.
//!
//! On platforms without pidfds there is no equivalent reservation, so
//! [`PinnedLeader::pin`] returns `None` and callers must refuse the signal.

use std::{fmt, io, process::Child};
#[cfg(target_os = "linux")]
use std::{
    os::fd::{AsFd as _, BorrowedFd},
    os::linux::process::PidFd,
};

/// A leader identity pinned by its spawn-time pidfd for later signalling.
///
/// The value is obtained from the child's spawn-time pidfd and held through
/// group and direct-child signalling. Dropping it closes the cloned pidfd.
pub struct PinnedLeader {
    /// Linux spawn-time pidfd naming the original leader.
    #[cfg(target_os = "linux")]
    anchor: PidFd,
}

impl fmt::Debug for PinnedLeader {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PinnedLeader(..)")
    }
}

impl PinnedLeader {
    /// Pins `child`'s leader identity, or reports that it cannot be pinned on
    /// this platform.
    ///
    /// On Linux the child must have been spawned with a spawn-time pidfd
    /// (`CommandExt::create_pidfd(true)`). The pin keeps a clone of that
    /// pidfd, which the kernel bound to the original child at creation, so a
    /// later reap and numeric PID reuse cannot retarget it. Without the
    /// spawn-time pidfd, `None` is returned and signalling must be refused.
    #[must_use]
    pub fn pin(child: &Child) -> Option<Self> {
        #[cfg(target_os = "linux")]
        {
            use std::os::linux::process::ChildExt as _;

            let spawn = child.pidfd().ok()?;
            let anchor = PidFd::from(spawn.as_fd().try_clone_to_owned().ok()?);
            Some(Self { anchor })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = child;
            None
        }
    }

    /// Borrows the spawn-time pidfd for non-reaping exit observation.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn as_fd(&self) -> BorrowedFd<'_> { self.anchor.as_fd() }

    /// Sends `SIGKILL` to every process in the pinned leader's process group.
    ///
    /// `child` must be the child this pin was taken from. The signal goes
    /// through that child's spawn-time pidfd with
    /// `PIDFD_SIGNAL_PROCESS_GROUP`, so the kernel resolves the group from the
    /// original leader rather than a numeric ID. An already-empty group
    /// (`ESRCH`) is treated as success: there is no descendant left to stop.
    ///
    /// # Parameters
    ///
    /// - `child`: the child whose spawn-time pidfd this pin keeps.
    ///
    /// # Errors
    ///
    /// Returns the operating-system error from `pidfd_send_signal` except
    /// `ESRCH`, or [`io::ErrorKind::Unsupported`] on platforms without pidfds
    /// or when the child has no spawn-time pidfd.
    pub fn kill_group(&self, child: &Child) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            use std::os::{linux::process::ChildExt as _, unix::process::ChildExt as _};

            if child.pidfd().is_err() {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "the child has no spawn-time pidfd",
                ));
            }
            map_esrch(child.send_process_group_signal(libc::SIGKILL))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = child;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "a pinned leader cannot be signalled on this platform",
            ))
        }
    }

    /// Sends `SIGKILL` to the pinned leader itself.
    ///
    /// The signal goes through the spawn-time pidfd, so a reaped leader's
    /// numeric PID cannot redirect it to a replacement. An already-gone
    /// leader (`ESRCH`) is treated as success.
    ///
    /// # Errors
    ///
    /// Returns the operating-system error from `pidfd_send_signal` except
    /// `ESRCH`, or [`io::ErrorKind::Unsupported`] on platforms without pidfds.
    pub fn kill_leader(&self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            map_esrch(self.anchor.kill())
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "a pinned leader cannot be signalled on this platform",
            ))
        }
    }
}

/// Treats `ESRCH` as success: the pinned leader or its group is already gone.
#[cfg(target_os = "linux")]
fn map_esrch(result: io::Result<()>) -> io::Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.raw_os_error() == Some(libc::ESRCH) => Ok(()),
        Err(error) => Err(error),
    }
}
