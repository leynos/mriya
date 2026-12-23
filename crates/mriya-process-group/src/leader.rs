//! A pinned leader identity for signalling a process group safely.
//!
//! A numeric PID or process-group ID can be reused once the original leader
//! has been reaped by another reaper or by automatic child reaping. Linux
//! pidfds avoid that lookup: a pidfd opened for the leader keeps referring to
//! that process, and `pidfd_send_signal` with
//! `PIDFD_SIGNAL_PROCESS_GROUP` resolves the group from the pinned process
//! rather than from a numeric ID.
//!
//! On platforms without pidfds there is no equivalent reservation, so
//! [`PinnedLeader::pin`] returns `None` and callers must refuse the signal.

use std::{fmt, io, process::Child};

/// A leader identity pinned for later signalling.
///
/// The value is obtained before the leader can be reaped and held through
/// group and direct-child signalling. Dropping it closes the underlying
/// pidfd.
pub struct PinnedLeader {
    /// Linux pidfd referring to the original leader.
    #[cfg(target_os = "linux")]
    fd: mio_pidfd::PidFd,
}

impl fmt::Debug for PinnedLeader {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PinnedLeader(..)")
    }
}

impl PinnedLeader {
    /// Pins `child`'s current leader identity, or reports that it cannot be
    /// pinned on this platform.
    ///
    /// On Linux this opens a pidfd for the child's PID. Callers must verify
    /// immediately afterwards that the child was still unreaped, so a pidfd
    /// opened after an external reap cannot be mistaken for the original
    /// leader.
    #[must_use]
    pub fn pin(child: &Child) -> Option<Self> {
        #[cfg(target_os = "linux")]
        {
            mio_pidfd::PidFd::new(child).ok().map(|fd| Self { fd })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = child;
            None
        }
    }

    /// Sends `SIGKILL` to every process in the pinned leader's process group.
    ///
    /// An already-empty group (`ESRCH`) is treated as success: there is no
    /// descendant left to stop. Any other error is returned so the caller can
    /// report that the group may have survived.
    ///
    /// # Errors
    ///
    /// Returns the operating-system error from `pidfd_send_signal` except
    /// `ESRCH`, or [`io::ErrorKind::Unsupported`] on platforms without pidfds.
    pub fn kill_group(&self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            send_signal(&self.fd, libc::PIDFD_SIGNAL_PROCESS_GROUP)
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the pinned process group cannot be signalled on this platform",
            ))
        }
    }

    /// Sends `SIGKILL` to the pinned leader itself.
    ///
    /// A leader that is already gone (`ESRCH`) is treated as success: the
    /// pidfd cannot have been retargeted to a replacement process.
    ///
    /// # Errors
    ///
    /// Returns the operating-system error from `pidfd_send_signal` except
    /// `ESRCH`, or [`io::ErrorKind::Unsupported`] on platforms without pidfds.
    pub fn kill_leader(&self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            send_signal(&self.fd, 0)
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the pinned leader cannot be signalled on this platform",
            ))
        }
    }
}

/// Sends `SIGKILL` through `fd` with `flags`, treating `ESRCH` as success.
#[cfg(target_os = "linux")]
fn send_signal(fd: &mio_pidfd::PidFd, flags: u32) -> io::Result<()> {
    match fd.send_signal(libc::SIGKILL, None, flags) {
        Ok(()) => Ok(()),
        Err(error) if error.raw_os_error() == Some(libc::ESRCH) => Ok(()),
        Err(error) => Err(error),
    }
}
