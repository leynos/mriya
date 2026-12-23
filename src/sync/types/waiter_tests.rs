//! Exit-notice publication, delivery and the stop sequence of the bounded
//! waiter.
//!
//! The exit tests drive the shared completion slot and the channel directly,
//! so publication and delivery are controlled independently without a real
//! process. The stop tests drive a real sleeping child with a recording
//! signaller, so no test here reaches `/bin/kill`; a regression in the stop
//! sequence cannot signal anything.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use super::{
    CompletionSlot,
    ExitSignal,
    ExitWait,
    StopRequest,
    WaiterReport,
    request_stop,
    wait_for_exit,
};

/// A completion published in time is accepted when first observed after the
/// deadline.
///
/// The waiter publishes the completion instant before it sends its exit
/// notice. A caller that only reaches the slot after the deadline must still
/// accept the exit recorded before it, with no reliance on sleeps or
/// scheduling: the recorded instant is placed in the past and the slot is
/// populated before the call.
#[test]
fn a_published_timely_exit_is_accepted_when_first_observed_after_the_deadline() {
    let (_sender, receiver) = std::sync::mpsc::channel::<ExitSignal>();
    let now = Instant::now();
    let exit_at = now
        .checked_sub(Duration::from_secs(2))
        .expect("the test instant is newer than two seconds");
    let deadline = now
        .checked_sub(Duration::from_secs(1))
        .expect("the test instant is newer than one second");
    let completion: CompletionSlot = Arc::new(Mutex::new(Some(exit_at)));

    let outcome = wait_for_exit(&receiver, &completion, deadline);

    assert!(
        matches!(outcome, ExitWait::Exited(at) if at == exit_at),
        "{outcome:?}"
    );
}

/// A timely notice with an empty slot accepts the exit.
///
/// The slot is deliberately left empty, so only the channel notice can
/// establish the exit. Both instants lie in the future relative to the call,
/// so the wait has no timing dependence.
#[test]
fn a_timely_delivered_notice_accepts_the_exit_without_slot_publication() {
    let (sender, receiver) = std::sync::mpsc::channel();
    let exit_at = Instant::now();
    let deadline = exit_at + Duration::from_secs(10);
    sender
        .send(ExitSignal::Exited(exit_at))
        .expect("the receiver outlives the send");
    let completion: CompletionSlot = Arc::new(Mutex::new(None));

    let outcome = wait_for_exit(&receiver, &completion, deadline);

    assert!(
        matches!(outcome, ExitWait::Exited(at) if at == exit_at),
        "{outcome:?}"
    );
}

/// A notice first observed after expiry expires the wait.
///
/// The slot stays empty and the deadline is already in the past, so an exit
/// notice waiting in the channel cannot revive a completion the caller did
/// not observe in time.
#[test]
fn a_notice_delivered_after_expiry_expires_the_wait() {
    let (sender, receiver) = std::sync::mpsc::channel();
    let now = Instant::now();
    let exit_at = now
        .checked_sub(Duration::from_secs(2))
        .expect("the test instant is newer than two seconds");
    let deadline = now
        .checked_sub(Duration::from_secs(1))
        .expect("the test instant is newer than one second");
    sender
        .send(ExitSignal::Exited(exit_at))
        .expect("the receiver outlives the send");
    let completion: CompletionSlot = Arc::new(Mutex::new(None));

    let outcome = wait_for_exit(&receiver, &completion, deadline);

    assert!(matches!(outcome, ExitWait::DeadlineReached), "{outcome:?}");
}

/// A completion published after the deadline expires the wait.
///
/// The slot warns the exit was recorded late, so expiry must win without a
/// stop being requested from the caller's path.
#[test]
fn a_late_published_exit_expires_the_wait() {
    let (_sender, receiver) = std::sync::mpsc::channel();
    let deadline = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .expect("a past instant");
    let completion: CompletionSlot = Arc::new(Mutex::new(Some(Instant::now())));

    let outcome = wait_for_exit(&receiver, &completion, deadline);

    assert!(matches!(outcome, ExitWait::DeadlineReached), "{outcome:?}");
}

/// A closed channel without a notice reports a failed wait, not a hang.
#[test]
fn a_closed_channel_without_publication_reports_failure() {
    let (sender, receiver) = std::sync::mpsc::channel::<ExitSignal>();
    drop(sender);
    let deadline = Instant::now() + Duration::from_secs(10);
    let completion: CompletionSlot = Arc::new(Mutex::new(None));

    let outcome = wait_for_exit(&receiver, &completion, deadline);

    assert!(matches!(outcome, ExitWait::Failed(_)), "{outcome:?}");
}

/// A stop request returns the waiter's cleanup note when one arrives.
#[test]
fn a_stop_request_returns_the_reported_cleanup_note() {
    let stop = StopRequest::default();
    let (sender, receiver) = std::sync::mpsc::channel();
    sender
        .send(WaiterReport::new(
            Err(std::io::Error::other("unused")),
            Some(String::from(" (could not stop the process group: denied)")),
        ))
        .expect("the receiver outlives the send");

    let note = request_stop(&stop, &receiver);

    assert!(stop.is_requested());
    assert_eq!(note, " (could not stop the process group: denied)");
}

/// An unanswered stop request is reported as unconfirmed.
#[test]
fn an_unanswered_stop_request_is_reported_unconfirmed() {
    let stop = StopRequest::default();
    let (_sender, receiver) = std::sync::mpsc::channel();

    let note = request_stop(&stop, &receiver);

    assert!(note.contains("not confirmed"), "{note:?}");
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
