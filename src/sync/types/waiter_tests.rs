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
/// The slot may be published before the caller reads it (delivery is merely
/// delayed) or filled by the waiter just after the caller reads an empty one.
/// Either way the report proves the child finished inside the deadline, so the
/// result is accepted; only an expired completion requests a stop.
#[rstest]
#[case::delivery_delayed(Some(Instant::now()), true)]
#[case::slot_read_too_early(None, false)]
fn a_timely_completion_is_accepted_however_delivery_is_observed(
    #[case] published: Option<Instant>,
    #[case] expects_stop: bool,
) {
    let (sender, receiver) = std::sync::mpsc::channel();
    let completion = Arc::new(Mutex::new(published));
    let stop = StopRequest::default();
    let target = WaitTarget {
        stop: &stop,
        deadline: Instant::now() + Duration::from_secs(30),
        program: "test",
    };
    thread::spawn(move || {
        let status = std::process::Command::new("true")
            .status()
            .expect("true should run");
        drop(sender.send(WaiterReport {
            outcome: Ok(status),
            completed_at: Instant::now(),
            stop_note: None,
        }));
    });

    let result = drain_or_expire(&receiver, &completion, &target);

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        stop.is_requested(),
        expects_stop,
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

    use std::{
        cell::Cell,
        io,
        os::unix::process::CommandExt as _,
        process::{Child, Command},
        thread,
        time::{Duration, Instant},
    };

    use mriya_process_group::SignallableGroup;

    use super::super::stop_child_with;

    /// How long a child may take to die and be reaped.
    const REAP_BUDGET: Duration = Duration::from_secs(5);

    /// Starts a sleeping child that leads its own process group, as a bounded
    /// command's child does.
    fn grouped_sleep() -> Child {
        Command::new("sleep")
            .arg("120")
            .process_group(0)
            .spawn()
            .expect("sleep should start")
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

    /// An admitted group is signalled once and the child is stopped.
    #[test]
    fn an_admitted_group_is_signalled_and_the_child_is_stopped() {
        let mut child = grouped_sleep();
        let own_group = child.id();
        let group = SignallableGroup::new(own_group).expect("a spawned child has an ordinary ID");
        let signalled = Cell::new(None);

        let note = stop_child_with(&mut child, Some(group), |id| {
            signalled.set(Some(id.get()));
            Ok(())
        });

        assert_eq!(signalled.get(), Some(own_group));
        assert!(note.is_empty(), "{note:?}");
        assert!(
            wait_until_reaped(&mut child),
            "the child must be stopped and reaped"
        );
    }

    /// Without a group the signal is never sent, but the child still stops.
    #[test]
    fn without_a_group_only_the_direct_child_is_stopped() {
        let mut child = grouped_sleep();
        let signalled = Cell::new(false);

        let note = stop_child_with(&mut child, None, |_| {
            signalled.set(true);
            Ok(())
        });

        assert!(
            !signalled.get(),
            "no group was created, so none is signalled"
        );
        assert!(note.is_empty(), "{note:?}");
        assert!(
            wait_until_reaped(&mut child),
            "the direct child must be stopped and reaped"
        );
    }

    /// A signaller that cannot run is reported and the child still stops.
    #[test]
    fn a_failed_group_signal_is_reported_and_the_child_is_stopped() {
        let mut child = grouped_sleep();
        let group = SignallableGroup::new(child.id()).expect("a spawned child has an ordinary ID");

        let note = stop_child_with(&mut child, Some(group), |_| {
            Err(io::Error::other("no kill binary"))
        });

        assert_eq!(note, " (could not stop the process group: no kill binary)");
        assert!(
            wait_until_reaped(&mut child),
            "the direct child must be stopped and reaped"
        );
    }
}
