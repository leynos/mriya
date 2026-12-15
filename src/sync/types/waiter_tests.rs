//! Completion delivery and the stop sequence of the bounded waiter.
//!
//! The drain tests drive the shared completion slot directly, so delivery
//! timing is specified without a real process. The stop tests drive a real
//! sleeping child with a recording signaller, so no test here reaches
//! `/bin/kill`; a regression in the stop sequence cannot signal anything.

use std::{
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use rstest::rstest;

use super::{StopRequest, WaitTarget, WaiterReport, drain_or_expire};
use crate::sync::SyncError;

/// A completion recorded in time is returned even when delivery is late.
///
/// The exit status and its completion instant are obtained before the timed
/// path, so nothing races process start-up against the stop-confirmation
/// grace. The deadline then falls between that completion and the read: the
/// report is delivered after the deadline, but the slot either already
/// records the timely completion or the waiter supplies one inside the grace.
/// Either way the result is accepted; only an expired completion requests a
/// stop.
#[rstest]
#[case::delivery_delayed(true)]
#[case::slot_read_too_early(false)]
fn a_timely_completion_is_accepted_however_delivery_is_observed(#[case] publishes_early: bool) {
    let status = std::process::Command::new("true")
        .status()
        .expect("true should run");
    let finished_at = Instant::now();
    let deadline = finished_at + Duration::from_millis(1);
    let (sender, receiver) = std::sync::mpsc::channel();
    sender
        .send(WaiterReport {
            outcome: Ok(status),
            completed_at: finished_at,
            stop_note: None,
        })
        .expect("the receiver outlives the send");
    // Read the slot only after the deadline has passed, so the timely report
    // really does arrive late.
    thread::sleep(Duration::from_millis(10));
    let completion = Arc::new(Mutex::new(publishes_early.then_some(finished_at)));
    let stop = StopRequest::default();
    let target = WaitTarget {
        stop: &stop,
        deadline,
        program: "test",
    };

    let result = drain_or_expire(&receiver, &completion, &target);

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        stop.is_requested(),
        !publishes_early,
        "only the expiry path may request a stop"
    );
}

/// A completion recorded after the deadline still expires.
///
/// The slot proves the waiter has already reaped the child, so the expiry
/// must not request a stop: its group ID may have been reused.
#[test]
fn a_late_completion_expires() {
    let (_sender, receiver) = std::sync::mpsc::channel();
    let completion = Arc::new(Mutex::new(Some(Instant::now())));
    let stop = StopRequest::default();
    let target = WaitTarget {
        stop: &stop,
        deadline: Instant::now()
            .checked_sub(Duration::from_secs(1))
            .expect("a past instant"),
        program: "test",
    };

    let result = drain_or_expire(&receiver, &completion, &target);

    assert!(
        matches!(result, Err(SyncError::DeadlineExceeded { .. })),
        "{result:?}"
    );
    assert!(
        !stop.is_requested(),
        "a reaped child must never have its group signalled"
    );
}

#[cfg(unix)]
mod stop_sequences {
    //! The stop sequence, driven with a recording signaller.
    //!
    //! One fixture owns the sleeping child and reaps it on drop, so every case
    //! shares the same cleanup and a failure cannot leave a child behind. No
    //! case reaches `/bin/kill` or signals a raw numeric group: the signaller
    //! is a recording closure, and the only signal the fixture sends is the
    //! direct child's own `kill`.

    use std::{
        cell::Cell,
        io,
        os::unix::process::CommandExt as _,
        process::{Child, Command},
        thread,
        time::{Duration, Instant},
    };

    use mriya_process_group::SignallableGroup;
    use rstest::{fixture, rstest};

    use super::super::stop_child_with;

    /// How long a child may take to die and be reaped.
    const REAP_BUDGET: Duration = Duration::from_secs(5);

    /// A sleeping child that leads its own process group, as a bounded
    /// command's child does, reaped when the fixture is dropped.
    struct GroupedSleep {
        /// The sleeping child.
        child: Child,
        /// The child's own process-group ID.
        group_id: u32,
    }

    impl Drop for GroupedSleep {
        fn drop(&mut self) {
            // The child's own handle is safe to kill; its group is never
            // signalled here.
            self.child.kill().ok();
            self.child.wait().ok();
        }
    }

    /// Starts a sleeping child in its own process group.
    #[fixture]
    fn grouped_sleep() -> GroupedSleep {
        let child = Command::new("sleep")
            .arg("120")
            .process_group(0)
            .spawn()
            .expect("sleep should start");
        let group_id = child.id();
        GroupedSleep { child, group_id }
    }

    /// Waits for `child` to be reaped, reporting whether it was.
    fn wait_until_reaped(child: &mut Child) -> bool {
        let deadline = Instant::now() + REAP_BUDGET;
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(_)) => return true,
                Ok(None) => thread::sleep(Duration::from_millis(5)),
                Err(_) => return false,
            }
        }
        false
    }

    /// What one case expects from the stop sequence.
    enum Expected {
        /// The group is admitted and signalled once.
        SignalsGroup,
        /// No group exists, so nothing is signalled.
        SignalsNothing,
        /// The signaller fails and the note records why.
        ReportsFailure,
    }

    /// The stop sequence's signal outcome and diagnostic match the case.
    #[rstest]
    #[case::admitted_group(Expected::SignalsGroup)]
    #[case::absent_group(Expected::SignalsNothing)]
    #[case::failed_signal(Expected::ReportsFailure)]
    fn the_stop_sequence_signals_and_reaps_as_expected(
        #[case] expected: Expected,
        mut grouped_sleep: GroupedSleep,
    ) {
        let own_group = grouped_sleep.group_id;
        let signalled = Cell::new(None);
        let group = match expected {
            Expected::SignalsNothing => None,
            Expected::SignalsGroup | Expected::ReportsFailure => {
                Some(SignallableGroup::new(own_group).expect("a spawned child has an ordinary ID"))
            }
        };

        let note = match expected {
            Expected::ReportsFailure => stop_child_with(&mut grouped_sleep.child, group, |_| {
                Err(io::Error::other("no kill binary"))
            }),
            Expected::SignalsGroup | Expected::SignalsNothing => {
                stop_child_with(&mut grouped_sleep.child, group, |id| {
                    signalled.set(Some(id.get()));
                    Ok(())
                })
            }
        };

        match expected {
            Expected::SignalsGroup => {
                assert_eq!(signalled.get(), Some(own_group));
                assert!(note.is_empty(), "{note:?}");
            }
            Expected::SignalsNothing => {
                assert!(
                    signalled.get().is_none(),
                    "no group was created, so none is signalled"
                );
                assert!(note.is_empty(), "{note:?}");
            }
            Expected::ReportsFailure => {
                assert_eq!(note, " (could not stop the process group: no kill binary)");
            }
        }
        assert!(
            wait_until_reaped(&mut grouped_sleep.child),
            "the direct child must be stopped and reaped"
        );
    }
}
