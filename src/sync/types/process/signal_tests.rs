//! Unit tests for the process-group signal guard.
//!
//! `/bin/kill` reads `-<pgid>` as a signed 32-bit value, so `0`, `1` and IDs
//! above `i32::MAX` would signal far more than the child's group. None of
//! these tests may reach the real `/bin/kill`: if the guard regressed, a test
//! that did would itself run `kill -KILL -1`. They drive [`stop_group`] with a
//! recording signaller instead, and the stop sequence through
//! [`stop_tree`] with a real `sleep` child.

use std::{
    cell::Cell,
    io,
    os::unix::process::CommandExt as _,
    process::{Child, Command},
};

use proptest::prelude::*;
use rstest::rstest;

use super::{SignallableGroup, group_kill_args, stop_group, stop_tree};

/// The guard's verdict on `pgid`, as a plain ID.
fn admitted(pgid: u32) -> Option<u32> { SignallableGroup::new(pgid).map(SignallableGroup::get) }

/// Only an ordinary group ID may reach `kill -KILL -<pgid>`.
#[rstest]
#[case::own_group(0, None)]
#[case::every_process(1, None)]
#[case::smallest_ordinary(2, Some(2))]
#[case::largest_ordinary(2_147_483_647, Some(2_147_483_647))]
#[case::first_wrapping(2_147_483_648, None)]
#[case::wraps_to_minus_one(u32::MAX, None)]
fn only_ordinary_group_ids_are_signalled(#[case] pgid: u32, #[case] expected: Option<u32>) {
    assert_eq!(admitted(pgid), expected);
}

/// A refused group ID never reaches the signaller and is named in the note.
#[rstest]
#[case::own_group(0)]
#[case::every_process(1)]
#[case::first_wrapping(2_147_483_648)]
#[case::wraps_to_minus_one(u32::MAX)]
fn a_refused_group_is_never_signalled(#[case] pgid: u32) {
    let signalled = Cell::new(None);

    let note = stop_group(Some(pgid), |id| {
        signalled.set(Some(id.get()));
        Ok(())
    });

    assert_eq!(signalled.get(), None);
    assert_eq!(
        note,
        format!(" (refused to signal process group {pgid}: not an ordinary group ID)")
    );
}

/// Without a group there is nothing to signal and nothing to report.
#[test]
fn no_group_signals_nothing() {
    let signalled = Cell::new(false);

    let note = stop_group(None, |_| {
        signalled.set(true);
        Ok(())
    });

    assert!(!signalled.get());
    assert!(note.is_empty(), "{note:?}");
}

/// An ordinary group is signalled once, with its own ID, and leaves no note.
#[test]
fn an_ordinary_group_is_signalled_with_its_id() {
    let signalled = Cell::new(None);

    let note = stop_group(Some(4_242), |id| {
        signalled.set(Some(id.get()));
        Ok(())
    });

    assert_eq!(signalled.get(), Some(4_242));
    assert!(note.is_empty(), "{note:?}");
}

/// A signaller that cannot run is reported in the note.
#[test]
fn a_failed_signal_is_reported() {
    let note = stop_group(Some(4_242), |_| Err(io::Error::other("no kill binary")));

    assert_eq!(note, " (could not stop the process group: no kill binary)");
}

/// An admitted group is stopped with `SIGKILL` addressed to the whole group.
#[test]
fn the_group_kill_targets_the_group_with_sigkill() {
    let group = SignallableGroup::new(2).expect("2 is an ordinary group ID");

    assert_eq!(group_kill_args(group), ["-KILL", "-2"]);
}

/// Spawns a harmless child that leads its own process group, as a bounded
/// command's child does.
fn group_leader() -> io::Result<Child> { Command::new("sleep").arg("30").process_group(0).spawn() }

/// The stop sequence refuses a bad group, names it, and still stops the child.
#[rstest]
#[case::own_group(0)]
#[case::every_process(1)]
#[case::first_wrapping(2_147_483_648)]
#[case::wraps_to_minus_one(u32::MAX)]
fn stopping_a_tree_refuses_a_bad_group_and_still_stops_the_child(#[case] pgid: u32) {
    let mut child = group_leader().expect("sleep should start");
    let signalled = Cell::new(None);

    let note = stop_tree(&mut child, Some(pgid), |id| {
        signalled.set(Some(id.get()));
        Ok(())
    });

    assert_eq!(signalled.get(), None);
    assert_eq!(
        note,
        format!(" (refused to signal process group {pgid}: not an ordinary group ID)")
    );
    assert!(
        child
            .try_wait()
            .expect("the child should be waitable")
            .is_some(),
        "the child should have been stopped and reaped"
    );
}

/// The stop sequence signals the child's own group once and stops the child.
#[test]
fn stopping_a_tree_signals_the_group_of_the_child() {
    let mut child = group_leader().expect("sleep should start");
    let pgid = child.id();
    let signalled = Cell::new(None);

    let note = stop_tree(&mut child, Some(pgid), |id| {
        signalled.set(Some(id.get()));
        Ok(())
    });

    assert_eq!(signalled.get(), Some(pgid));
    assert!(note.is_empty(), "{note:?}");
    assert!(
        child
            .try_wait()
            .expect("the child should be waitable")
            .is_some(),
        "the child should have been stopped and reaped"
    );
}

proptest! {
    /// Exactly the IDs in `2..=i32::MAX` are admitted, unchanged.
    #[test]
    fn admits_exactly_the_ordinary_range(pgid in any::<u32>()) {
        let is_ordinary = (2..=i32::MAX.unsigned_abs()).contains(&pgid);
        prop_assert_eq!(admitted(pgid), is_ordinary.then_some(pgid));
    }

    /// Whatever the ID, the signaller only ever sees an admitted one.
    #[test]
    fn the_signaller_only_sees_admitted_ids(pgid in any::<u32>()) {
        let signalled = Cell::new(None);
        let note = stop_group(Some(pgid), |id| {
            signalled.set(Some(id.get()));
            Ok(())
        });
        prop_assert_eq!(signalled.get(), admitted(pgid));
        prop_assert_eq!(note.is_empty(), signalled.get().is_some());
    }
}
