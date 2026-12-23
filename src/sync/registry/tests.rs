//! Unit tests for wait-error classification and termination notes.
//!
//! The tests need the registry's private state, so this module is declared
//! only under `cfg(test)` and uses the registry's internals directly.

use std::io;

use rstest::rstest;

use super::{terminate::terminate_with, wait::is_transient_wait_error, *};
#[cfg(unix)]
use crate::sync::types::StopOutcome;

/// Only an interrupted or not-yet-ready wait can be retried safely.
#[rstest]
#[case::interrupted(io::ErrorKind::Interrupted, true)]
#[case::would_block(io::ErrorKind::WouldBlock, true)]
#[case::other(io::ErrorKind::Other, false)]
fn only_transient_wait_errors_are_retried(#[case] kind: io::ErrorKind, #[case] expected: bool) {
    assert_eq!(is_transient_wait_error(&io::Error::from(kind)), expected);
}

/// A refused group is reported back to the caller, and the reaped guard
/// makes a second termination a no-op rather than a second signal.
///
/// The refusal is driven through an injected recording signaller: a production
/// termination here would hand `pgid: Some(0)` to `/bin/kill`, and if the
/// refusal guard regressed the test would signal the test runner's own process
/// group instead of reporting a failure.
#[cfg(unix)]
#[test]
fn a_refused_group_note_is_returned_with_the_termination() {
    use std::cell::Cell;
    // A real child is registered so the reaped guard has a leader to stop, but
    // the refusal is proven separately: the group ID is refused before the
    // signaller is reached, so no process group is ever signalled.
    use std::{os::unix::process::CommandExt as _, process::Command};

    use mriya_process_group::SignallableGroup;

    use crate::sync::types::stop_tree;
    let mut child = Command::new("true")
        .process_group(0)
        .spawn()
        .expect("the probe child should start");
    let signalled = Cell::new(None);
    let refused = stop_tree(&mut child, Some(0), None, |group: SignallableGroup| {
        signalled.set(Some(group.get()));
        Ok(())
    })
    .note;

    assert_eq!(
        signalled.get(),
        None,
        "a refused group must not be signalled"
    );
    assert!(
        refused.contains("refused to signal process group 0"),
        "{refused:?}"
    );

    // The stored-note contract: a reaped registration keeps returning the note
    // it stored, so a caller that composes its result late still sees it.
    let id = NEXT_CHILD_ID.fetch_add(1, Ordering::Relaxed);
    lock_registry().children.push(RegisteredChild {
        id,
        scope: None,
        child,
        pgid: Some(0),
        pin: None,
        exited: true,
        release: LeaderRelease::Reaped,
        exit_status: None,
        terminated: true,
        stop_note: Some(refused.clone()),
        retained_after_runner: false,
    });

    let note = terminate_registered_child(id);
    assert_eq!(note, refused, "the stored refusal note must be returned");
    assert_eq!(
        terminate_registered_child(id),
        note,
        "a reaped child must never be signalled again, but its note is kept"
    );

    deregister_child(id);
}

/// A group is never signalled once its leader has been reaped: the group ID
/// may have been reused by an unrelated process by then.
#[cfg(unix)]
#[test]
fn a_reaped_leaders_group_is_not_signalled() {
    use std::process::Command;

    let mut child = Command::new("true")
        .spawn()
        .expect("the probe child should start");
    child.wait().expect("the probe child must be reaped");
    let id = NEXT_CHILD_ID.fetch_add(1, Ordering::Relaxed);
    lock_registry().children.push(RegisteredChild {
        id,
        scope: None,
        child,
        pgid: Some(4_242),
        pin: None,
        exited: true,
        release: LeaderRelease::Reaped,
        exit_status: None,
        terminated: false,
        stop_note: None,
        retained_after_runner: false,
    });

    let mut signalled = None;
    let note = {
        let mut registry = lock_registry();
        let entry = registry
            .children
            .iter_mut()
            .find(|entry| entry.id == id)
            .expect("the test registration is present");
        terminate_with(entry, |_child, pgid, _pin| {
            signalled = pgid;
            StopOutcome {
                note: String::from("a stopped closure must not be called"),
                reaped: false,
            }
        })
    };

    assert_eq!(
        signalled, None,
        "a reaped leader's group must not be stopped"
    );
    assert!(
        note.contains("may have been reused") && note.contains("descendant may remain alive"),
        "{note:?}"
    );
    assert_eq!(
        terminate_registered_child(id),
        note,
        "a second sweep must keep the survivor warning without signalling"
    );
    deregister_child(id);
}

/// An exited leader stays unreaped until its group has been stopped, so its
/// process-group ID stays reserved through signal delivery.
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
fn a_polled_exit_keeps_the_leader_unreaped_until_its_group_is_stopped() {
    use std::{os::unix::process::CommandExt as _, process::Command};

    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

    let scope = Some(u64::MAX - 13);
    let mut command = Command::new("sh");
    command.args(["-c", "exit 7"]).process_group(0);
    #[cfg(target_os = "linux")]
    {
        use std::os::linux::process::CommandExt as _;
        command.create_pidfd(true);
    }
    let child = command.spawn().expect("the probe child should start");
    let pid = Pid::from_child(&child);
    let (id, _) = register_child(scope, child, true);

    let status = wait_for_registered_child(id).expect("the child exit is observed");
    assert_eq!(status.code(), Some(7), "the observed exit status is kept");

    let (exited, reaped) = {
        let registry = lock_registry();
        let entry = registry
            .children
            .iter()
            .find(|entry| entry.id == id)
            .expect("the test registration is present");
        (entry.exited, entry.release.is_released())
    };
    assert!(exited, "the exit must be recorded");
    assert!(
        !reaped,
        "an exited leader must remain unreaped until its group is stopped"
    );
    let still_waitable = waitid(
        WaitId::Pid(pid),
        WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
    )
    .expect("waitid on the zombie must succeed");
    assert!(
        still_waitable.is_some(),
        "the unreaped leader must still reserve its PID and PGID"
    );

    let note = complete_registered_child(id);
    assert!(note.is_empty(), "{note:?}");
    assert!(
        matches!(
            waitid(
                WaitId::Pid(pid),
                WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
            ),
            Err(_) | Ok(None)
        ),
        "completion must reap the leader and release its group ID"
    );
    deregister_child(id);
}

/// A child registered under a scope that was never swept is not
/// pre-cancelled.
#[cfg(target_os = "linux")]
#[test]
fn a_child_registered_under_an_uncancelled_scope_starts_uncancelled() {
    use std::{
        os::{linux::process::CommandExt as _, unix::process::CommandExt as _},
        process::Command,
    };

    let child = Command::new("sleep")
        .arg("120")
        .process_group(0)
        .create_pidfd(true)
        .spawn()
        .expect("the sleep child should start");
    // A scope no sweep has named: `u64::MAX - 7` is never allocated.
    let scope = Some(u64::MAX - 7);
    let (id, already_cancelled) = register_child(scope, child, true);

    assert!(!already_cancelled, "an unnamed scope is not cancelled");

    drop(terminate_registered_child(id));
    deregister_child(id);
}

/// A child registered after its scope was swept is terminated at
/// registration, so the run does not wait for it to finish on its own.
///
/// The registry's cancellation check is the guard: registering under an
/// already-swept scope reports the cancellation, and the runner terminates
/// the child through the same path a signal uses.
#[cfg(target_os = "linux")]
#[test]
fn a_child_registered_after_its_scope_was_cancelled_is_terminated() {
    use std::{
        os::{linux::process::CommandExt as _, unix::process::CommandExt as _},
        process::Command,
    };

    let scope = Some(u64::MAX - 11);
    kill_active_children(scope);

    let child = Command::new("sleep")
        .arg("120")
        .process_group(0)
        .create_pidfd(true)
        .spawn()
        .expect("the sleep child should start");
    let (id, already_cancelled) = register_child(scope, child, true);

    assert!(
        already_cancelled,
        "a child registered after the sweep must learn of it"
    );
    // The runner terminates it immediately; prove the child is reaped
    // without waiting for its own 120-second sleep.
    let note = terminate_registered_child(id);
    assert!(
        !child_is_running(id),
        "the child must be reaped at registration: {note:?}"
    );
    deregister_child(id);
}

/// Reports whether the registered child `id` is still unreaped.
///
/// Reads the registry rather than the process table, so the answer comes
/// from the same state the runner uses. A registration that is gone is not
/// running.
#[cfg(unix)]
fn child_is_running(id: u64) -> bool {
    lock_registry()
        .children
        .iter()
        .find(|entry| entry.id == id)
        .is_some_and(|entry| !entry.release.is_released())
}

/// A group-stop note stored by a signal sweep is returned by the runner's
/// later read, so a surviving descendant is still reported.
///
/// The registration is already reaped by the time the note is stored, as it is
/// after a signal sweep, so this case needs no live child: it asserts only the
/// composition contract, not the signal itself.
#[cfg(unix)]
#[test]
fn a_stored_stop_note_is_returned_after_the_child_is_reaped() {
    use std::{os::unix::process::CommandExt as _, process::Command};

    let child = Command::new("true")
        .process_group(0)
        .spawn()
        .expect("the probe child should start");
    let id = NEXT_CHILD_ID.fetch_add(1, Ordering::Relaxed);
    let note = String::from(" (could not stop the process group: permission denied)");
    lock_registry().children.push(RegisteredChild {
        id,
        scope: None,
        child,
        pgid: Some(0),
        pin: None,
        exited: true,
        release: LeaderRelease::Reaped,
        exit_status: None,
        terminated: true,
        stop_note: Some(note.clone()),
        retained_after_runner: false,
    });

    assert_eq!(
        terminate_registered_child(id),
        note,
        "a reaped child's stored note must still reach the runner"
    );

    deregister_child(id);
}
