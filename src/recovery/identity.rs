//! Identity of the process that owns a recovery journal.
//!
//! A process id alone cannot prove ownership: ids are reused, so the kernel's
//! start time for that id is recorded too. Both must match for the owner to
//! count as alive. A start time that cannot be read is *not* evidence that the
//! owner exited: the process may still be running, so callers treat that case
//! as unidentified rather than dead.

use std::io;

use cap_std::{ambient_authority, fs_utf8::Dir};
use serde::{Deserialize, Serialize};

/// How a recorded owner's liveness could be established.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Liveness {
    /// The same process id and start time are present.
    Alive,
    /// The process is gone, or its id now names a different process.
    Exited,
    /// The start time could not be read, so the owner may still be running.
    Unidentified,
}

/// Source of the identity recorded in a journal or claim.
///
/// The store and the claim path ask this port for the process that owns a
/// record rather than reading `/proc` themselves, so a test can record a fixed
/// identity and a host without `/proc` records none. [`AmbientIdentity`] is
/// the production implementation.
pub trait IdentitySource: Send + Sync {
    /// Returns the current process, or `None` where `/proc` is unavailable.
    fn current(&self) -> Option<ProcessIdentity>;
}

/// Production identity source: the current process's `/proc` entry.
#[derive(Clone, Copy, Debug, Default)]
pub struct AmbientIdentity;

impl IdentitySource for AmbientIdentity {
    fn current(&self) -> Option<ProcessIdentity> { ProcessIdentity::current() }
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
    /// Captures the current process, or `None` where `/proc` is unavailable.
    #[must_use]
    pub fn current() -> Option<Self> {
        let pid = std::process::id();
        Some(Self {
            pid,
            start_time: process_start_time(pid)?,
        })
    }

    /// Reports whether this exact process is still running.
    ///
    /// # Returns
    ///
    /// `true` only when the same process id and start time are present.
    /// `false` covers both an exited owner and one whose liveness cannot be
    /// read ([`Liveness::Unidentified`]), so a `false` result alone does not
    /// establish that cleanup is safe: the unidentified case may still be
    /// running. Callers that act on the answer must use [`Self::liveness`] to
    /// tell the two apart.
    #[must_use]
    pub fn is_alive(&self) -> bool { self.liveness() == Liveness::Alive }

    /// Classifies the recorded process as alive, exited, or unidentified.
    ///
    /// Only a readable start time that differs, or a missing process, proves
    /// that the owner exited. An unreadable `/proc` entry stays unidentified so
    /// a permission problem cannot make a live owner look dead.
    ///
    /// # Returns
    ///
    /// [`Liveness::Alive`] when the id and start time match,
    /// [`Liveness::Exited`] when the id is gone or now names a different
    /// process, and [`Liveness::Unidentified`] when the start time cannot be
    /// read. Only [`Liveness::Exited`] proves the owner is gone.
    #[must_use]
    pub fn liveness(&self) -> Liveness {
        let Ok(proc_dir) = Dir::open_ambient_dir("/proc", ambient_authority()) else {
            return Liveness::Unidentified;
        };
        liveness_in(&proc_dir, self.pid, self.start_time)
    }
}

/// Classifies `pid` against `expected` using `proc_dir` as the proc filesystem.
///
/// Separated from [`ProcessIdentity::liveness`] so tests can present a
/// synthetic `/proc` without reading the host's process table.
fn liveness_in(proc_dir: &Dir, pid: u32, expected: u64) -> Liveness {
    match read_start_time(proc_dir, pid) {
        StartTime::Found(start) if start == expected => Liveness::Alive,
        // A readable but different start time means the id was reused; an
        // absent entry means the process exited. Both prove it is not the
        // recorded owner.
        StartTime::Found(_) | StartTime::Absent => Liveness::Exited,
        StartTime::Unreadable => Liveness::Unidentified,
    }
}

/// What reading `/proc/<pid>/stat` established.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StartTime {
    /// The start time was read.
    Found(u64),
    /// The process entry does not exist, so the process has exited.
    Absent,
    /// The entry exists but could not be read or parsed.
    Unreadable,
}

/// Reads the kernel start time of `pid` beneath `proc_dir`.
fn read_start_time(proc_dir: &Dir, pid: u32) -> StartTime {
    let stat_path = format!("{pid}/stat");
    match proc_dir.read_to_string(stat_path.as_str()) {
        Ok(stat) => parse_start_time(&stat).map_or(StartTime::Unreadable, StartTime::Found),
        Err(error) if error.kind() == io::ErrorKind::NotFound => StartTime::Absent,
        Err(_) => StartTime::Unreadable,
    }
}

/// Reads field 22 (`starttime`) from `/proc/<pid>/stat`.
///
/// The `comm` field can contain spaces and parentheses, so parsing starts after
/// the last `)`.
fn process_start_time(pid: u32) -> Option<u64> {
    let proc_dir = Dir::open_ambient_dir("/proc", ambient_authority()).ok()?;
    match read_start_time(&proc_dir, pid) {
        StartTime::Found(start) => Some(start),
        StartTime::Absent | StartTime::Unreadable => None,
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

    use super::{Liveness, StartTime, liveness_in, read_start_time};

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

    #[rstest]
    fn a_matching_start_time_is_alive() {
        let (_temp, dir) = proc_dir();
        dir.create_dir("42")
            .expect("the pid directory must be created");
        dir.write("42/stat", stat_body(42, 700))
            .expect("the stat file must be written");

        assert_eq!(liveness_in(&dir, 42, 700), Liveness::Alive);
        assert_eq!(read_start_time(&dir, 42), StartTime::Found(700));
    }

    #[rstest]
    fn a_different_start_time_has_exited() {
        let (_temp, dir) = proc_dir();
        dir.create_dir("42")
            .expect("the pid directory must be created");
        dir.write("42/stat", stat_body(42, 999))
            .expect("the stat file must be written");

        assert_eq!(liveness_in(&dir, 42, 700), Liveness::Exited);
    }

    #[rstest]
    fn a_missing_process_has_exited() {
        let (_temp, dir) = proc_dir();

        assert_eq!(read_start_time(&dir, 42), StartTime::Absent);
        assert_eq!(liveness_in(&dir, 42, 700), Liveness::Exited);
    }

    #[rstest]
    fn an_unreadable_entry_is_unidentified() {
        let (_temp, dir) = proc_dir();
        // A directory where the stat file is expected makes the read fail with
        // an error other than `NotFound`, the shape of a permission problem.
        dir.create_dir("42")
            .expect("the pid directory must be created");
        dir.create_dir("42/stat")
            .expect("the unreadable entry must be created");

        assert_eq!(read_start_time(&dir, 42), StartTime::Unreadable);
        assert_eq!(liveness_in(&dir, 42, 700), Liveness::Unidentified);
    }

    #[rstest]
    fn an_unparsable_entry_is_unidentified() {
        let (_temp, dir) = proc_dir();
        dir.create_dir("42")
            .expect("the pid directory must be created");
        dir.write("42/stat", "not a stat line")
            .expect("the stat file must be written");

        assert_eq!(read_start_time(&dir, 42), StartTime::Unreadable);
        assert_eq!(liveness_in(&dir, 42, 700), Liveness::Unidentified);
    }
}
