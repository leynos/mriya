//! Unit tests for the process-group signal guard.
//!
//! `/bin/kill` reads `-<pgid>` as a signed 32-bit value, so `0`, `1` and IDs
//! above `i32::MAX` would signal far more than the child's group. None of
//! these tests may reach the real `/bin/kill`: if the guard regressed, a test
//! that did would itself run `kill -KILL -1`. They drive [`stop_group`] with a
//! recording signaller instead, and the stop sequence through [`stop_tree`]
//! with a real `sleep` child and a pinned leader identity. On Linux the pin is
//! a pidfd; on fallback platforms it is absent and the stop sequence refuses
//! the signal with a survivor warning.

use std::{cell::Cell, io, os::unix::process::CommandExt as _, process::Command};
#[cfg(target_os = "linux")]
use std::{sync::mpsc, thread, time::Duration};

use mriya_process_group::{PinnedLeader, SignallableGroup};
use proptest::prelude::*;
use rstest::rstest;

use super::group_stop::{StopOutcome as ProcessStopOutcome, stop_group, stop_tree};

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
#[cfg(target_os = "linux")]
const STOP_BUDGET: Duration = Duration::from_secs(5);

/// What one stop sequence did to a real, long-lived child.
#[cfg(target_os = "linux")]
struct StopObservation {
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
/// sends nothing, so only the pinned direct-child signal can end it in time.
/// The stop runs on a worker thread so the deadline holds even when the signal
/// fails.
///
/// `requested` maps the child's own group ID to the ID handed to `stop_tree`.
///
/// # Errors
///
/// Returns why the stop could not be observed: the budget ran out, or the
/// child could not be started or waited on.
#[cfg(target_os = "linux")]
fn stop_in_time(requested: fn(u32) -> u32) -> Result<StopObservation, String> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut command = Command::new("sleep");
        command.arg("120").process_group(0);
        #[cfg(target_os = "linux")]
        {
            use std::os::linux::process::CommandExt as _;
            command.create_pidfd(true);
        }
        let outcome = command.spawn().and_then(|mut child| {
            let own_group = child.id();
            let pin = PinnedLeader::pin(&child);
            let signalled = Cell::new(None);
            let outcome = stop_tree(&mut child, Some(requested(own_group)), pin.as_ref(), |id| {
                signalled.set(Some(id.get()));
                Ok(())
            });
            let reaped = child.try_wait()?.is_some();
            Ok(StopObservation {
                own_group,
                signalled: signalled.get(),
                note: outcome.note,
                reaped: outcome.reaped && reaped,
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
#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
#[test]
fn an_exited_leader_stays_unreaped_while_the_signaller_runs() {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

    let mut command = Command::new("sh");
    command.args(["-c", "exit 3"]).process_group(0);
    #[cfg(target_os = "linux")]
    {
        use std::os::linux::process::CommandExt as _;
        command.create_pidfd(true);
    }
    let mut child = command.spawn().expect("the probe child should start");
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

    let pin = PinnedLeader::pin(&child);
    let outcome: ProcessStopOutcome = stop_tree(
        &mut child,
        Some(group_id),
        pin.as_ref(),
        |group: SignallableGroup| {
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
        },
    );

    assert!(outcome.note.is_empty(), "{:?}", outcome.note);
}

/// An unpinned leader is refused without signalling, and a survivor warning is
/// reported for both the group and the direct child.
#[test]
fn an_unpinned_leader_is_refused_with_a_survivor_warning() {
    let mut child = Command::new("true")
        .process_group(0)
        .spawn()
        .expect("the probe child should start");
    let group_id = child.id();
    let signalled = Cell::new(false);

    let outcome = stop_tree(
        &mut child,
        Some(group_id),
        None,
        |_group: SignallableGroup| {
            signalled.set(true);
            Ok(())
        },
    );
    let note = outcome.note;

    assert!(!signalled.get(), "an unpinned group must not be signalled");
    assert!(
        note.contains("identity could not be verified")
            && note.contains("neither its process group nor its process ID")
            && note.contains("descendant may remain alive"),
        "{note:?}"
    );
    let _status = child.wait();
}

/// An unpinned stale group ID never reaches the injected signaller.
///
/// The numeric ID is deliberately one the test does not own, and the injected
/// signaller proves the refusal happens before any delivery attempt. No real
/// signal path is used.
#[test]
fn an_unpinned_stale_group_id_is_not_signalled() {
    let mut child = Command::new("true")
        .process_group(0)
        .spawn()
        .expect("the probe child should start");
    let signalled = Cell::new(false);

    let outcome = stop_tree(&mut child, Some(4_242), None, |_group: SignallableGroup| {
        signalled.set(true);
        Ok(())
    });
    let note = outcome.note;

    assert!(
        !signalled.get(),
        "a stale group ID must not be signalled without a pin"
    );
    assert!(
        note.contains("identity could not be verified")
            && note.contains("neither its process group nor its process ID")
            && note.contains("descendant may remain alive"),
        "{note:?}"
    );
    let _status = child.wait();
}

/// Platforms without pidfds refuse to signal even a present unpinned leader.
#[cfg(not(target_os = "linux"))]
#[test]
fn fallback_platforms_refuse_unpinned_group_signals() {
    let mut child = Command::new("true")
        .process_group(0)
        .spawn()
        .expect("the probe child should start");
    let group_id = child.id();
    assert!(
        PinnedLeader::pin(&child).is_none(),
        "a fallback platform has no pidfd pin"
    );
    let signalled = Cell::new(false);

    let outcome = stop_tree(
        &mut child,
        Some(group_id),
        None,
        |_group: SignallableGroup| {
            signalled.set(true);
            Ok(())
        },
    );
    let note = outcome.note;

    assert!(!signalled.get(), "a fallback platform must not signal");
    assert!(
        note.contains("identity could not be verified")
            && note.contains("descendant may remain alive"),
        "{note:?}"
    );
    let _status = child.wait();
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
