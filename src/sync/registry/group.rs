//! Proof that a process group still belongs to the run that started it.
//!
//! A registered leader is reaped as soon as its waiter observes the exit, which
//! frees its process-group ID for reuse. A descendant the launcher left behind
//! can still be in that group, and cancellation must stop it. Signalling the
//! group blindly would risk reaching an unrelated group whose leader reused
//! the ID, so the registry only signals a reaped leader's group while this
//! module proves the group is still the run's.
//!
//! The proof is a read-only scan of the process table: a group is the run's own
//! only when it still has members and none of them is a leader holding the
//! group ID. A fresh group is always created by a leader whose process ID *is*
//! the group ID, so a process with that ID means the ID was reaped, freed, and
//! reused. A group with members but no such leader can only be the remnant of
//! the run's own leader, because its ID is still reserved by a live member.
//!
//! The scan is separated into a function that takes the proc directory, so a
//! test can present a synthetic process table instead of the host's, exactly as
//! the journal-owner liveness check does.

use std::io;

use cap_std::{ambient_authority, fs_utf8::Dir};

/// What a scan of the process table established about a group.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GroupOwnership {
    /// The group has the run's members and no reused leader, so it is safe to
    /// signal.
    Ours,
    /// A process holding the group ID exists, so the ID was reused.
    Reused,
    /// The group has no members; there is nothing left to signal.
    Empty,
    /// The table could not be read, so nothing is proven.
    Unreadable,
}

/// Classifies the process group `pgid` from the process table under `proc_dir`.
///
/// Only a conclusive scan yields [`GroupOwnership::Ours`]: a table that cannot
/// be opened, or an entry that cannot be read, is unsure and never authorizes a
/// signal.
pub(super) fn group_ownership_in(proc_dir: &Dir, pgid: u32) -> GroupOwnership {
    let Ok(entries) = proc_dir.read_dir(".") else {
        return GroupOwnership::Unreadable;
    };
    let mut has_member = false;
    for listed in entries {
        let Ok(directory_entry) = listed else {
            return GroupOwnership::Unreadable;
        };
        let Ok(name) = directory_entry.file_name() else {
            return GroupOwnership::Unreadable;
        };
        let Some(process_id) = numeric_name(name.as_str()) else {
            continue;
        };
        match inspect_process(proc_dir, process_id, pgid) {
            ProcessMembership::Unreadable => return GroupOwnership::Unreadable,
            ProcessMembership::LeaderReused => return GroupOwnership::Reused,
            ProcessMembership::Member => has_member = true,
            ProcessMembership::Absent => {}
        }
    }
    if has_member {
        GroupOwnership::Ours
    } else {
        GroupOwnership::Empty
    }
}

/// What one process-table entry established about its group membership.
enum ProcessMembership {
    /// The process is in `pgid` and its own ID is not the group ID.
    Member,
    /// The process holds the group ID itself, so that ID was reused.
    LeaderReused,
    /// The process is in another group, or exited during the scan.
    Absent,
    /// The entry could not be read or understood.
    Unreadable,
}

/// Classifies one process-table entry against `pgid`.
fn inspect_process(proc_dir: &Dir, process_id: u32, pgid: u32) -> ProcessMembership {
    let stat_path = format!("{process_id}/stat");
    // A process that exited between the directory read and the stat read is
    // gone, which proves nothing either way beyond its absence.
    let stat = match proc_dir.read_to_string(stat_path.as_str()) {
        Ok(stat) => stat,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return ProcessMembership::Absent,
        Err(_) => return ProcessMembership::Unreadable,
    };
    let Some(group) = ProcessGroup::parse(&stat) else {
        return ProcessMembership::Unreadable;
    };
    if group.pgid != pgid {
        return ProcessMembership::Absent;
    }
    // A process whose own ID is the group ID is a leader, so the ID was
    // reaped and reused.
    if process_id == pgid {
        ProcessMembership::LeaderReused
    } else {
        ProcessMembership::Member
    }
}

/// Classifies `pgid` against the host's process table.
///
/// A host without a readable `/proc` has no proof, so it is reported as
/// [`GroupOwnership::Unreadable`] rather than assumed safe.
pub(super) fn group_ownership(pgid: u32) -> GroupOwnership {
    let Ok(dir) = Dir::open_ambient_dir("/proc", ambient_authority()) else {
        return GroupOwnership::Unreadable;
    };
    group_ownership_in(&dir, pgid)
}

/// The parts of `/proc/<pid>/stat` this proof reads.
struct ProcessGroup {
    /// Process-group ID the process belongs to.
    pgid: u32,
}

impl ProcessGroup {
    /// Reads the group ID from a `/proc/<pid>/stat` body.
    ///
    /// Parsing starts after the last `)`, because the `comm` field can contain
    /// spaces and parentheses.
    fn parse(stat: &str) -> Option<Self> {
        let (_, after_comm) = stat.rsplit_once(')')?;
        let mut fields = after_comm.split_whitespace();
        // After `comm`, the fields are state (3), ppid (4), then pgrp (5).
        let pgid = fields.nth(2)?.parse().ok()?;
        Some(Self { pgid })
    }
}

/// Returns `text` as a process ID, or `None` when it is not one.
fn numeric_name(text: &str) -> Option<u32> { text.parse().ok() }

#[cfg(test)]
mod tests {
    //! Group classification against a synthetic process table.

    use camino::Utf8Path;
    use cap_std::{ambient_authority, fs_utf8::Dir};
    use rstest::rstest;
    use tempfile::TempDir;

    use super::{GroupOwnership, group_ownership_in};

    /// Builds `/proc/<pid>/stat` with `group` as the process-group field.
    fn stat_body(pid: u32, group: u32) -> String {
        // Fields after `comm` are state, ppid, then pgrp.
        format!("{pid} (test process) S 1 {group} 0 0\n")
    }

    /// Builds a synthetic process table from `(pid, pgid)` pairs.
    fn proc_dir(processes: &[(u32, u32)]) -> (TempDir, Dir) {
        let temp = TempDir::new().expect("a temporary directory must be created");
        let root = Utf8Path::from_path(temp.path()).expect("the temporary path must be UTF-8");
        let dir = Dir::open_ambient_dir(root, ambient_authority())
            .expect("the temporary directory must open");
        dir.write("uptime", "1 1\n").expect("a non-numeric entry");
        for (pid, pgid) in processes {
            dir.create_dir(pid.to_string())
                .expect("the pid directory must be created");
            dir.write(format!("{pid}/stat"), stat_body(*pid, *pgid))
                .expect("the stat file must be written");
        }
        (temp, dir)
    }

    /// A leaderless group with a member is the run's own remnant.
    #[rstest]
    fn a_group_with_a_member_and_no_leader_is_ours() {
        // Group 9003's leader was PID 9003 and has been reaped; 9004 and 9005
        // are descendants still in the group. Two other groups are present so
        // the scan must pick out 9003 rather than count any member.
        let (_temp, dir) = proc_dir(&[(9001, 1), (9002, 9002), (9004, 9003), (9005, 9003)]);

        assert_eq!(group_ownership_in(&dir, 9003), GroupOwnership::Ours);
    }

    /// A process whose own ID is the group ID is a reused leader, so the group
    /// must never be signalled.
    #[rstest]
    fn a_group_with_a_leader_of_that_id_is_reused() {
        let (_temp, dir) = proc_dir(&[(7001, 7001), (7002, 7001)]);

        assert_eq!(group_ownership_in(&dir, 7001), GroupOwnership::Reused);
    }

    /// A group with no members has nothing to stop and must not be signalled.
    #[rstest]
    fn a_group_with_no_members_is_empty() {
        let (_temp, dir) = proc_dir(&[(8001, 1), (8002, 8003)]);

        assert_eq!(group_ownership_in(&dir, 8004), GroupOwnership::Empty);
    }

    /// A process that exits during the scan is simply absent.
    #[rstest]
    fn a_missing_stat_entry_is_not_a_member() {
        let (temp, dir) = proc_dir(&[(6001, 6001)]);
        // A directory with no stat file models a process that exited before
        // it could be read.
        dir.create_dir("6002")
            .expect("the pid directory must be created");

        assert_eq!(group_ownership_in(&dir, 6002), GroupOwnership::Empty);
        drop(temp);
    }
}
