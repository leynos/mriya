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
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};

use mriya_process_group::SignallableGroup;
use proptest::prelude::*;
use rstest::rstest;

use super::group_stop::{stop_group, stop_tree};

/// The guard's verdict on `pgid`, as a plain ID.
fn admitted(pgid: u32) -> Option<u32> { SignallableGroup::new(pgid).map(SignallableGroup::get) }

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

/// How long a stop sequence may take before a test treats it as hung.
const STOP_BUDGET: Duration = Duration::from_secs(5);

/// What one stop sequence did to a real, long-lived child.
struct StopOutcome {
    /// The child's own process-group ID.
    own_group: u32,
    /// The group the recording signaller was handed, if any.
    signalled: Option<u32>,
    /// The note `stop_tree` returned.
    note: String,
    /// Whether the child had exited and been reaped afterwards.
    reaped: bool,
}

/// Runs [`stop_tree`] on a harmless `sleep` child that leads its own process
/// group, as a bounded command's child does, and requires it to finish within
/// [`STOP_BUDGET`].
///
/// The child sleeps far longer than the budget and the recording signaller
/// sends nothing, so only `stop_tree`'s own `child.kill()` can end it in time.
/// Without that call `stop_tree` blocks in `child.wait()`, and this helper
/// fails the test when the budget runs out rather than passing slowly. The
/// stop runs on a worker thread so the deadline holds even then.
///
/// `requested` maps the child's own group ID to the ID handed to `stop_tree`.
///
/// # Errors
///
/// Returns why the stop could not be observed: the budget ran out, or the
/// child could not be started or waited on.
fn stop_in_time(requested: fn(u32) -> u32) -> Result<StopOutcome, String> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let outcome = Command::new("sleep")
            .arg("120")
            .process_group(0)
            .spawn()
            .and_then(|mut child| {
                let own_group = child.id();
                let signalled = Cell::new(None);
                let note = stop_tree(&mut child, Some(requested(own_group)), |id| {
                    signalled.set(Some(id.get()));
                    Ok(())
                });
                let reaped = child.try_wait()?.is_some();
                Ok(StopOutcome {
                    own_group,
                    signalled: signalled.get(),
                    note,
                    reaped,
                })
            });
        sender.send(outcome).ok();
    });
    match receiver.recv_timeout(STOP_BUDGET) {
        Ok(observed) => {
            observed.map_err(|err| format!("sleep should start and stay waitable: {err}"))
        }
        Err(err) => Err(format!(
            "stop_tree should stop its child within the budget: {err}"
        )),
    }
}

/// The stop sequence refuses a bad group, names it, and still stops the child.
#[rstest]
#[case::own_group(|_| 0)]
#[case::every_process(|_| 1)]
#[case::first_wrapping(|_| 2_147_483_648)]
#[case::wraps_to_minus_one(|_| u32::MAX)]
fn stopping_a_tree_refuses_a_bad_group_and_still_stops_the_child(#[case] bad: fn(u32) -> u32) {
    let outcome = stop_in_time(bad).expect("the stop sequence should finish in time");
    let pgid = bad(outcome.own_group);

    assert_eq!(outcome.signalled, None);
    assert_eq!(
        outcome.note,
        format!(" (refused to signal process group {pgid}: not an ordinary group ID)")
    );
    assert!(
        outcome.reaped,
        "the child should have been stopped and reaped"
    );
}

/// The stop sequence signals the child's own group once and stops the child.
#[test]
fn stopping_a_tree_signals_the_group_of_the_child() {
    let outcome = stop_in_time(|own| own).expect("the stop sequence should finish in time");

    assert_eq!(outcome.signalled, Some(outcome.own_group));
    assert!(outcome.note.is_empty(), "{:?}", outcome.note);
    assert!(
        outcome.reaped,
        "the child should have been stopped and reaped"
    );
}

/// An exited leader stays unreaped while the injected signaller runs, so a
/// replacement cannot take over its process-group ID before delivery.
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
#[test]
fn an_exited_leader_stays_unreaped_while_the_signaller_runs() {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

    let mut child = Command::new("sh")
        .arg("-c")
        .arg("exit 3")
        .process_group(0)
        .spawn()
        .expect("the probe child should start");
    let group_id = child.id();
    let child_pid = Pid::from_child(&child);
    let deadline = std::time::Instant::now() + STOP_BUDGET;
    loop {
        let observed = waitid(
            WaitId::Pid(child_pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        )
        .expect("waitid on the probe child must succeed");
        if observed.is_some() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the probe child must exit within the budget"
        );
        thread::sleep(Duration::from_millis(5));
    }

    let note = stop_tree(&mut child, Some(group_id), |group: SignallableGroup| {
        assert_eq!(group.get(), group_id, "the child's own group is signalled");
        let observed = waitid(
            WaitId::Pid(child_pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        )
        .expect("the zombie leader must remain waitable during delivery");
        assert!(
            observed.is_some(),
            "the exited leader must stay unreaped until the signal returns"
        );
        Ok(())
    });

    assert!(note.is_empty(), "{note:?}");
}

proptest! {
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
