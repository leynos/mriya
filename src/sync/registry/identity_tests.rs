//! Deterministic process-identity and wait-failure tests for the registry.
//!
//! These tests inject wait observations and identity checks so an externally
//! reaped leader, an `ECHILD` wait failure, and a reap during cancellation are
//! exercised without relying on a real race. No test reaches `/bin/kill` with
//! a stale or refused identity.

#[cfg(unix)]
use std::io;

use super::*;
#[cfg(unix)]
use super::{identity::LeaderCheck, terminate::terminate_checked};
#[cfg(unix)]
use crate::sync::types::StopOutcome;

/// An `ECHILD` wait failure means another reaper may have released the
/// leader's PID, so neither its process group nor its direct child is
/// signalled, the original wait error is preserved, and a survivor warning is
/// stored.
#[cfg(unix)]
#[test]
fn an_echild_wait_failure_refuses_signalling_and_keeps_the_error() {
    use std::process::Command;

    let mut child = Command::new("true")
        .spawn()
        .expect("the probe child should start");
    child
        .wait()
        .expect("the probe child must be reaped externally");
    let id = NEXT_CHILD_ID.fetch_add(1, Ordering::Relaxed);
    push_held_test_child(id, child);

    let failure = poll_registered_child_with(id, |_| {
        Err(io::Error::from_raw_os_error(
            rustix::io::Errno::CHILD.raw_os_error(),
        ))
    })
    .expect_err("an ECHILD wait failure must surface");
    assert_eq!(
        failure.error.raw_os_error(),
        Some(rustix::io::Errno::CHILD.raw_os_error()),
        "ECHILD is preserved"
    );
    assert!(
        failure.stop_note.contains("identity could not be verified")
            && failure
                .stop_note
                .contains("neither its process group nor its process ID"),
        "{:?}",
        failure.stop_note
    );

    let mut signalled = false;
    let note = {
        let mut registry = lock_registry();
        let entry = registry
            .children
            .iter_mut()
            .find(|entry| entry.id == id)
            .expect("the test registration is present");
        let note = terminate_checked(
            entry,
            |_| panic!("a lost leader must not be identity-checked again"),
            |_child, _pgid, _pin| {
                signalled = true;
                StopOutcome {
                    note: String::from("a lost leader must not be signalled"),
                    reaped: false,
                }
            },
        );
        assert!(
            entry.release.is_lost(),
            "the identity loss must be recorded"
        );
        assert!(
            entry.release.is_released(),
            "the leader must be treated as released"
        );
        note
    };
    assert!(!signalled, "no stale signal may be sent");
    assert_eq!(note, failure.stop_note, "the survivor warning is kept");
    let later =
        poll_registered_child_with(id, |_| panic!("a lost leader must not be observed again"))
            .expect_err("a lost leader must not make the waiter spin with no status");
    assert_eq!(later.stop_note, failure.stop_note);
    deregister_child(id);
}

/// If another reaper releases the leader while cancellation is deciding to
/// stop it, the fresh identity check refuses both the group and direct-child
/// signals and records a survivor warning.
#[cfg(unix)]
#[test]
fn reaping_during_cancellation_refuses_group_and_child_signals() {
    use std::process::Command;

    let child = Command::new("true")
        .spawn()
        .expect("the probe child should start");
    let id = NEXT_CHILD_ID.fetch_add(1, Ordering::Relaxed);
    lock_registry().children.push(RegisteredChild {
        id,
        scope: None,
        child,
        pgid: Some(4_242),
        pin: None,
        exited: false,
        release: LeaderRelease::Held,
        exit_status: None,
        terminated: false,
        stop_note: None,
        retained_after_runner: false,
    });

    let mut signalled = false;
    let note = {
        let mut registry = lock_registry();
        let entry = registry
            .children
            .iter_mut()
            .find(|entry| entry.id == id)
            .expect("the test registration is present");
        let note = terminate_checked(
            entry,
            |probe_child| {
                probe_child
                    .wait()
                    .expect("the probe child should be reaped");
                LeaderCheck::Lost
            },
            |_child, _pgid, _pin| {
                signalled = true;
                StopOutcome {
                    note: String::from("a reaped leader must not be signalled"),
                    reaped: false,
                }
            },
        );
        assert!(
            entry.release.is_lost(),
            "the identity loss must be recorded"
        );
        assert!(entry.terminated, "the registration must be marked handled");
        note
    };
    assert!(
        !signalled,
        "no stale group or direct-child signal may be sent"
    );
    assert!(
        note.contains("identity could not be verified")
            && note.contains("a descendant may remain alive"),
        "{note:?}"
    );
    deregister_child(id);
}

/// Adds a held test registration with a placeholder group ID.
///
/// The caller drives wait and identity checks directly, so no real group is
/// signalled through this placeholder.
#[cfg(unix)]
fn push_held_test_child(id: u64, child: std::process::Child) {
    lock_registry().children.push(RegisteredChild {
        id,
        scope: None,
        child,
        pgid: Some(4_242),
        pin: None,
        exited: false,
        release: LeaderRelease::Held,
        exit_status: None,
        terminated: false,
        stop_note: None,
        retained_after_runner: false,
    });
}

/// An unreaped zombie leader still reserves its process group, so cancellation
/// after observing its exit safely signals the group and reaps it.
#[cfg(target_os = "linux")]
#[test]
fn an_unreaped_zombie_leader_is_safely_terminated() {
    use std::{os::unix::process::CommandExt as _, process::Command};

    let child = Command::new("sh")
        .arg("-c")
        .arg("exit 7")
        .process_group(0)
        .spawn()
        .expect("the probe child should start");
    let (id, _) = register_child(None, child, true);
    let status = wait_for_registered_child(id).expect("the child exit is observed");
    assert_eq!(status.code(), Some(7));

    let note = terminate_registered_child(id);
    assert!(note.is_empty(), "{note:?}");
    let reaped = lock_registry()
        .children
        .iter()
        .find(|entry| entry.id == id)
        .is_some_and(|entry| entry.release == LeaderRelease::Reaped && entry.terminated);
    assert!(
        reaped,
        "the zombie leader must be reaped after the group stop"
    );
    deregister_child(id);
}
