//! Identity of the process that owns a recovery journal.
//!
//! A process id alone cannot prove ownership: ids are reused, so the kernel's
//! start time for that id is recorded too. Both must match for the owner to
//! count as alive. A start time that cannot be read is *not* evidence that the
//! owner exited: the process may still be running, so [`ProcessIdentity::liveness`]
//! returns an [`IdentityReadError`] and callers map that error to the
//! unidentified policy class rather than dead.

use std::io;

use cap_std::{ambient_authority, fs_utf8::Dir};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// How a recorded owner's liveness could be established.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Liveness {
    /// The same process id and start time are present.
    Alive,
    /// The process is gone, or its id now names a different process.
    Exited,
    /// The owner's liveness could not be established, so it may still be
    /// running. Callers map an [`IdentityReadError`] to this policy class.
    Unidentified,
}

/// Source of the identity recorded in a journal or claim.
///
/// The store and the claim path ask this port for the process that owns a
/// record rather than reading `/proc` themselves, so a test can record a fixed
/// identity and a host without `/proc` records none. [`AmbientIdentity`] is
/// the production implementation.
pub trait IdentitySource: Send + Sync {
    /// Returns the current process identity.
    ///
    /// # Errors
    ///
    /// Returns a typed [`IdentityReadError`] when `/proc` cannot be opened or
    /// the current process's start time cannot be read or parsed.
    fn current(&self) -> Result<ProcessIdentity, IdentityReadError>;
}

/// Production identity source: the current process's `/proc` entry.
#[derive(Clone, Copy, Debug, Default)]
pub struct AmbientIdentity;

impl IdentitySource for AmbientIdentity {
    fn current(&self) -> Result<ProcessIdentity, IdentityReadError> { ProcessIdentity::current() }
}

/// Why the current process identity could not be read.
///
/// Each failure class stays distinct so a caller can tell an unavailable
/// proc filesystem from an unreadable or malformed entry. A platform without
/// `/proc` reports [`Self::ProcUnavailable`], which the journal and claim
/// paths treat as an ownerless record; the other classes remain errors so a
/// readable-looking host never silently loses an owner. Liveness checks return
/// these errors rather than reporting an unreadable owner as exited, and the
/// replay policies map them to [`Liveness::Unidentified`].
#[derive(Debug, Error)]
pub enum IdentityReadError {
    /// `/proc` could not be opened.
    #[error("could not open /proc to read the current process identity: {source}")]
    ProcUnavailable {
        /// Operating-system failure opening `/proc`.
        #[source]
        source: io::Error,
    },
    /// The entry for the current process does not exist.
    #[error("the /proc entry for process {pid} is missing")]
    EntryMissing {
        /// Process identifier whose entry is missing.
        pid: u32,
    },
    /// The entry for the current process could not be read.
    #[error("the /proc entry for process {pid} could not be read: {source}")]
    EntryUnreadable {
        /// Process identifier whose entry could not be read.
        pid: u32,
        /// Operating-system failure reading the entry.
        #[source]
        source: io::Error,
    },
    /// The entry exists but carries no parseable start time.
    #[error("the /proc entry for process {pid} has no readable start time")]
    StartTimeUnreadable {
        /// Process identifier whose entry is malformed.
        pid: u32,
    },
}

/// Identity of the process that owns a journal.
///
/// A process id alone is not enough: ids are reused, so the kernel's start time
/// for that id is recorded too. Both must match for the owner to count as
/// alive. On a platform without `/proc`, the owner is not identified and the
/// liveness check is unavailable, so `mriya recover` treats the journal as
/// possibly live until the operator passes `--force`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProcessIdentity {
    /// Process identifier.
    pub pid: u32,
    /// Kernel start time of that process, in clock ticks since boot.
    pub start_time: u64,
}

impl ProcessIdentity {
    /// Captures the current process identity.
    ///
    /// # Returns
    ///
    /// The current process id and its kernel start time.
    ///
    /// # Errors
    ///
    /// Returns [`IdentityReadError`] naming the class of failure when `/proc`
    /// cannot be opened or the current entry cannot be read or parsed.
    pub fn current() -> Result<Self, IdentityReadError> {
        let pid = std::process::id();
        let proc_dir = Dir::open_ambient_dir("/proc", ambient_authority())
            .map_err(|source| IdentityReadError::ProcUnavailable { source })?;
        let start_time = read_identity_in(&proc_dir, pid)?;
        Ok(Self { pid, start_time })
    }

    /// Reports whether this exact process is still running.
    ///
    /// # Returns
    ///
    /// `Ok(true)` only when the same process id and start time are present,
    /// and `Ok(false)` when the process exited or its id now names a different
    /// process. An unreadable `/proc` entry returns an [`IdentityReadError`]
    /// rather than `Ok(false)`, so a permission failure cannot make a live
    /// owner look dead.
    ///
    /// # Errors
    ///
    /// Returns [`IdentityReadError`] when `/proc` cannot be opened or this
    /// process's entry cannot be read or parsed.
    pub fn is_alive(&self) -> Result<bool, IdentityReadError> {
        self.liveness().map(|state| state == Liveness::Alive)
    }

    /// Classifies the recorded process as alive or exited.
    ///
    /// Only a readable start time that differs, or a missing process, proves
    /// that the owner exited. An unreadable `/proc` entry returns an error so
    /// a permission problem cannot make a live owner look dead; callers map
    /// that error to [`Liveness::Unidentified`].
    ///
    /// # Returns
    ///
    /// `Ok(Liveness::Alive)` when the id and start time match, and
    /// `Ok(Liveness::Exited)` when the id is gone or now names a different
    /// process. Only `Ok(Liveness::Exited)` proves the owner is gone.
    ///
    /// # Errors
    ///
    /// Returns [`IdentityReadError`] when `/proc` cannot be opened or the
    /// recorded entry cannot be read or parsed.
    pub fn liveness(&self) -> Result<Liveness, IdentityReadError> {
        let proc_dir = Dir::open_ambient_dir("/proc", ambient_authority())
            .map_err(|source| IdentityReadError::ProcUnavailable { source })?;
        liveness_in(&proc_dir, self.pid, self.start_time)
    }
}

/// Classifies `pid` against `expected` using `proc_dir` as the proc filesystem.
///
/// Separated from [`ProcessIdentity::liveness`] so tests can present a
/// synthetic `/proc` without reading the host's process table.
fn liveness_in(proc_dir: &Dir, pid: u32, expected: u64) -> Result<Liveness, IdentityReadError> {
    match read_start_time(proc_dir, pid) {
        StartTime::Found(start) if start == expected => Ok(Liveness::Alive),
        // A readable but different start time means the id was reused; an
        // absent entry means the process exited. Both prove it is not the
        // recorded owner.
        StartTime::Found(_) | StartTime::Absent => Ok(Liveness::Exited),
        StartTime::ReadFailed(source) => Err(IdentityReadError::EntryUnreadable { pid, source }),
        StartTime::Malformed => Err(IdentityReadError::StartTimeUnreadable { pid }),
    }
}

/// What reading `/proc/<pid>/stat` established.
#[derive(Debug)]
enum StartTime {
    /// The start time was read.
    Found(u64),
    /// The process entry does not exist, so the process has exited.
    Absent,
    /// The entry exists but could not be read.
    ReadFailed(io::Error),
    /// The entry exists but carries no parseable start time.
    Malformed,
}

/// Reads the kernel start time of `pid` beneath `proc_dir`.
fn read_start_time(proc_dir: &Dir, pid: u32) -> StartTime {
    let stat_path = format!("{pid}/stat");
    match proc_dir.read_to_string(stat_path.as_str()) {
        Ok(stat) => parse_start_time(&stat).map_or(StartTime::Malformed, StartTime::Found),
        Err(error) if error.kind() == io::ErrorKind::NotFound => StartTime::Absent,
        Err(error) => StartTime::ReadFailed(error),
    }
}

/// Reads the start time of `pid` under `proc_dir`, keeping failures typed.
fn read_identity_in(proc_dir: &Dir, pid: u32) -> Result<u64, IdentityReadError> {
    match read_start_time(proc_dir, pid) {
        StartTime::Found(start) => Ok(start),
        StartTime::Absent => Err(IdentityReadError::EntryMissing { pid }),
        StartTime::ReadFailed(source) => Err(IdentityReadError::EntryUnreadable { pid, source }),
        StartTime::Malformed => Err(IdentityReadError::StartTimeUnreadable { pid }),
    }
}

/// Parses the start time out of the contents of `/proc/<pid>/stat`.
fn parse_start_time(stat: &str) -> Option<u64> {
    let (_, after_comm) = stat.rsplit_once(')')?;
    let mut fields = after_comm.split_whitespace();
    // Fields after `comm` start at state (field 3), so `starttime` is the
    // twentieth value in this iterator.
    fields.nth(19)?.parse().ok()
}

#[cfg(test)]
mod tests {
    //! Liveness classification against a synthetic proc filesystem.

    use camino::Utf8Path;
    use cap_std::{ambient_authority, fs_utf8::Dir};
    use rstest::rstest;
    use tempfile::TempDir;

    use super::{
        IdentityReadError,
        Liveness,
        StartTime,
        liveness_in,
        read_identity_in,
        read_start_time,
    };

    /// Builds a `/proc/<pid>/stat` body whose start time is `start_time`.
    fn stat_body(pid: u32, start_time: u64) -> String {
        // Fields 4..=21 are padding so `starttime` lands at field 22, which is
        // the twentieth whitespace-separated value after `comm`.
        let padding = ["1"; 18].join(" ");
        format!("{pid} (test process) S {padding} {start_time} 0 0\n")
    }

    /// A synthetic proc directory and the capability that owns it.
    fn proc_dir() -> (TempDir, Dir) {
        let temp = TempDir::new().expect("a temporary directory must be created");
        let root = Utf8Path::from_path(temp.path()).expect("the temporary path must be UTF-8");
        let dir = Dir::open_ambient_dir(root, ambient_authority())
            .expect("the temporary directory must open");
        (temp, dir)
    }

    /// Creates the synthetic entry for `pid` with the given start time.
    fn write_stat(dir: &Dir, pid: u32, start_time: u64) {
        let pid_dir = pid.to_string();
        let stat_path = format!("{pid}/stat");
        dir.create_dir(pid_dir.as_str())
            .expect("the pid directory must be created");
        dir.write(stat_path.as_str(), stat_body(pid, start_time))
            .expect("the stat file must be written");
    }

    #[rstest]
    fn a_matching_start_time_is_alive() {
        let (_temp, dir) = proc_dir();
        write_stat(&dir, 42, 700);

        assert_eq!(
            liveness_in(&dir, 42, 700).expect("the entry is readable"),
            Liveness::Alive
        );
        assert!(matches!(read_start_time(&dir, 42), StartTime::Found(700)));
    }

    #[rstest]
    fn a_different_start_time_has_exited() {
        let (_temp, dir) = proc_dir();
        write_stat(&dir, 42, 999);

        assert_eq!(
            liveness_in(&dir, 42, 700).expect("a differing start time is readable"),
            Liveness::Exited
        );
    }

    #[rstest]
    fn a_missing_process_has_exited() {
        let (_temp, dir) = proc_dir();

        assert!(matches!(read_start_time(&dir, 42), StartTime::Absent));
        assert_eq!(
            liveness_in(&dir, 42, 700).expect("an absent entry is an exited owner"),
            Liveness::Exited
        );
    }

    #[rstest]
    fn an_unreadable_entry_is_an_error() {
        let (_temp, dir) = proc_dir();
        // A directory where the stat file is expected makes the read fail with
        // an error other than `NotFound`, the shape of a permission problem.
        dir.create_dir("42")
            .expect("the pid directory must be created");
        dir.create_dir("42/stat")
            .expect("the unreadable entry must be created");

        assert!(matches!(
            read_start_time(&dir, 42),
            StartTime::ReadFailed(_)
        ));
        assert!(matches!(
            liveness_in(&dir, 42, 700),
            Err(IdentityReadError::EntryUnreadable { pid: 42, .. })
        ));
        assert!(matches!(
            read_identity_in(&dir, 42),
            Err(IdentityReadError::EntryUnreadable { pid: 42, .. })
        ));
    }

    #[rstest]
    fn an_unparsable_entry_is_an_error() {
        let (_temp, dir) = proc_dir();
        dir.create_dir("42")
            .expect("the pid directory must be created");
        dir.write("42/stat", "not a stat line")
            .expect("the stat file must be written");

        assert!(matches!(read_start_time(&dir, 42), StartTime::Malformed));
        assert!(matches!(
            liveness_in(&dir, 42, 700),
            Err(IdentityReadError::StartTimeUnreadable { pid: 42 })
        ));
        assert!(matches!(
            read_identity_in(&dir, 42),
            Err(IdentityReadError::StartTimeUnreadable { pid: 42 })
        ));
    }

    #[rstest]
    fn a_missing_entry_reports_the_missing_pid() {
        let (_temp, dir) = proc_dir();

        assert!(matches!(
            read_identity_in(&dir, 42),
            Err(IdentityReadError::EntryMissing { pid: 42 })
        ));
    }

    #[rstest]
    fn an_unavailable_proc_filesystem_is_reported() {
        let (temp, _dir) = proc_dir();
        let root = Utf8Path::from_path(temp.path()).expect("the temporary path must be UTF-8");
        let missing = root.join("absent");

        let error = Dir::open_ambient_dir(&missing, ambient_authority())
            .map_err(|source| IdentityReadError::ProcUnavailable { source })
            .expect_err("a missing proc directory cannot open");

        assert!(matches!(error, IdentityReadError::ProcUnavailable { .. }));
    }
}
