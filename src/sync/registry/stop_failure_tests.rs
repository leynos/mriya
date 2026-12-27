//! Tests for a failed direct stop in the child registry.

use std::{
    os::{linux::process::CommandExt as _, unix::process::CommandExt as _},
    process::Command,
};

use mriya_process_group::PinnedLeader;

use super::{terminate::terminate_with, *};
use crate::sync::types::StopOutcome;

/// A failed direct stop leaves the leader registered so a later sweep can
/// retry, rather than marking it reaped and discarding the warning.
#[test]
fn a_failed_direct_stop_keeps_the_leader_registered() {
    let child = Command::new("sleep")
        .arg("120")
        .process_group(0)
        .create_pidfd(true)
        .spawn()
        .expect("the sleep child should start");
    let pgid = child.id();
    let pin = PinnedLeader::pin(&child).expect("a Linux child can be pinned");
    let id = NEXT_CHILD_ID.fetch_add(1, Ordering::Relaxed);
    lock_registry().children.push(RegisteredChild {
        id,
        scope: None,
        child,
        pgid: Some(pgid),
        pin: Some(pin),
        exited: false,
        release: LeaderRelease::Held,
        exit_status: None,
        terminated: false,
        stop_note: None,
        retained_after_runner: false,
    });

    let (note, terminated, release, exited, stop_note) = {
        let mut registry = lock_registry();
        let entry = registry
            .children
            .iter_mut()
            .find(|entry| entry.id == id)
            .expect("the test registration is present");
        let note = terminate_with(entry, |_child, _pgid, _pin| StopOutcome {
            note: String::from("failed direct stop"),
            reaped: false,
        });
        (
            note,
            entry.terminated,
            entry.release,
            entry.exited,
            entry.stop_note.clone(),
        )
    };
    assert_eq!(note, "failed direct stop");
    assert!(!terminated, "an unreaped leader is not terminated");
    assert_eq!(
        release,
        LeaderRelease::Held,
        "an unreaped leader keeps its identity reserved"
    );
    assert!(
        !exited,
        "a failed stop must not record the leader as exited"
    );
    assert_eq!(stop_note.as_deref(), Some("failed direct stop"));

    let retried = terminate_registered_child(id);
    assert!(
        retried.contains("failed direct stop"),
        "the earlier warning must remain: {retried:?}"
    );
    let handled = lock_registry()
        .children
        .iter()
        .find(|entry| entry.id == id)
        .is_some_and(|entry| entry.terminated && entry.release == LeaderRelease::Reaped);
    assert!(handled, "a later sweep must retry the stop and reap");
    deregister_child(id);
}
