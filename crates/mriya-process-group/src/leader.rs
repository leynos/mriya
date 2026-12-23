//! A pinned leader identity for signalling a process group safely.
//!
//! A numeric PID or process-group ID can be reused once the original leader
//! has been reaped by another reaper or by automatic child reaping. Linux
//! pidfds avoid that lookup: a pidfd bound to the leader at spawn keeps
//! referring to that process, and `pidfd_send_signal` with
//! `PIDFD_SIGNAL_PROCESS_GROUP` resolves the group from the pinned process
//! rather than from a numeric ID.
//!
//! The process-group pin is only accepted when it names the same process as
//! the spawn-time pidfd. A pidfd opened later from a numeric PID can name a
//! replacement process if the original was reaped and its PID reused, so the
//! pidfs inode of both pidfds is compared before the pin is returned. If the
//! spawn-time pidfd is unavailable or the identities differ,
//! [`PinnedLeader::pin`] returns `None` and callers must refuse the signal.
//!
//! On platforms without pidfds there is no equivalent reservation, so
//! [`PinnedLeader::pin`] returns `None` and callers must refuse the signal.

use std::{fmt, io, process::Child};
#[cfg(target_os = "linux")]
use std::{
    os::fd::{AsFd as _, AsRawFd as _, BorrowedFd, RawFd},
    os::linux::process::PidFd,
};

/// A leader identity pinned for later signalling.
///
/// The value is obtained from the child's spawn-time pidfd and held through
/// group and direct-child signalling. Dropping it closes the underlying
/// pidfds.
pub struct PinnedLeader {
    /// Linux spawn-time pidfd naming the original leader for exit observation.
    #[cfg(target_os = "linux")]
    anchor: PidFd,
    /// Linux pidfd used for process-group and direct-child signals.
    #[cfg(target_os = "linux")]
    fd: mio_pidfd::PidFd,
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
    /// On Linux the child must have been spawned with a race-free pidfd
    /// (`CommandExt::create_pidfd(true)`). The pin is accepted only when a
    /// pidfd opened for the leader's numeric PID names the same process as
    /// that spawn-time pidfd; this rejects a replacement that reused a reaped
    /// leader's PID before registration. Without the spawn-time pidfd, or when
    /// the identities differ, `None` is returned and signalling must be
    /// refused.
    #[must_use]
    pub fn pin(child: &Child) -> Option<Self> { Self::pin_for_pid(child, child.id()) }

    /// Pins `child`'s leader identity when the numeric PID resolves to `pid`.
    ///
    /// Production callers pass `child.id()`. Tests pass another live child's
    /// PID to simulate PID reuse between spawn and pin acquisition: the
    /// spawn-time pidfd still names `child`, while the pidfd opened for `pid`
    /// names the replacement, so the inode comparison refuses the pin.
    #[must_use]
    pub fn pin_for_pid(child: &Child, pid: u32) -> Option<Self> {
        #[cfg(target_os = "linux")]
        {
            use std::os::linux::process::ChildExt as _;

            let spawn_pidfd = child.pidfd().ok()?;
            let anchor = PidFd::from(spawn_pidfd.as_fd().try_clone_to_owned().ok()?);
            let spawn_inode = pidfd_identity(spawn_pidfd.as_raw_fd()).ok()?;
            let numeric_pid = i32::try_from(pid).ok()?;
            let fd = mio_pidfd::PidFd::open(numeric_pid, 0).ok()?;
            let pin_inode = pidfd_identity(fd.as_raw_fd()).ok()?;
            (spawn_inode == pin_inode).then_some(Self { anchor, fd })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (child, pid);
            None
        }
    }

    /// Borrows the spawn-time pidfd for non-reaping exit observation.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn as_fd(&self) -> BorrowedFd<'_> { self.anchor.as_fd() }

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
    pub fn kill_group(&self) -> io::Result<()> { self.signal(Self::group_signal_flags()) }

    /// Sends `SIGKILL` to the pinned leader itself.
    ///
    /// A leader that is already gone (`ESRCH`) is treated as success: the
    /// pidfd cannot have been retargeted to a replacement process.
    ///
    /// # Errors
    ///
    /// Returns the operating-system error from `pidfd_send_signal` except
    /// `ESRCH`, or [`io::ErrorKind::Unsupported`] on platforms without pidfds.
    pub fn kill_leader(&self) -> io::Result<()> { self.signal(0) }

    /// Flag that makes `pidfd_send_signal` resolve the pinned leader's group.
    #[cfg(target_os = "linux")]
    const fn group_signal_flags() -> u32 { libc::PIDFD_SIGNAL_PROCESS_GROUP }

    /// Fallback flag value for platforms without pidfds.
    #[cfg(not(target_os = "linux"))]
    const fn group_signal_flags() -> u32 { 0 }

    /// Sends `SIGKILL` through the signalling pidfd with `flags`.
    #[cfg(target_os = "linux")]
    fn signal(&self, flags: u32) -> io::Result<()> { send_signal(&self.fd, flags) }

    /// Refuses to signal because no pidfd is available on this platform.
    #[cfg(not(target_os = "linux"))]
    fn signal(&self, _flags: u32) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "a pinned leader cannot be signalled on this platform",
        ))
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

/// Reads the pidfs mount and inode identifying the process named by `raw_fd`.
///
/// Two pidfds for the same original process report the same mount and inode
/// even after that process is reaped, while a replacement that reused its
/// numeric PID receives a different inode. The spawn-time pidfd stays open
/// for the comparison, so the original inode cannot be recycled while this
/// check runs.
#[cfg(target_os = "linux")]
fn pidfd_identity(raw_fd: RawFd) -> io::Result<(u64, u64)> {
    use cap_std::{ambient_authority, fs::Dir};

    let fdinfo = Dir::open_ambient_dir("/proc/self/fdinfo", ambient_authority())?;
    let contents = fdinfo.read_to_string(raw_fd.to_string())?;
    let field = |name: &str| {
        contents.lines().find_map(|line| {
            line.strip_prefix(name)
                .and_then(|value| value.trim().parse::<u64>().ok())
        })
    };
    let mount = field("mnt_id:")
        .ok_or_else(|| io::Error::other("pidfd fdinfo did not report a mount id"))?;
    let inode =
        field("ino:").ok_or_else(|| io::Error::other("pidfd fdinfo did not report an inode"))?;
    Ok((mount, inode))
}
