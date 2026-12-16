//! Unit tests for wait-error classification and termination notes.
//!
//! The tests need the registry's private state, so this module is declared
//! only under `cfg(test)` and uses the registry's internals directly.

use std::io;

use rstest::rstest;

use super::{wait::is_transient_wait_error, *};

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
#[cfg(unix)]
#[test]
fn a_refused_group_note_is_returned_with_the_termination() {
    use std::{os::unix::process::CommandExt as _, process::Command};

    let child = Command::new("sleep")
        .arg("120")
        .process_group(0)
        .spawn()
        .expect("the sleep child should start");
    let id = NEXT_CHILD_ID.fetch_add(1, Ordering::Relaxed);
    lock_registry().children.push(RegisteredChild {
        id,
        scope: None,
        child,
        pgid: Some(0),
        reaped: false,
        stop_note: None,
    });

    let note = terminate_registered_child(id);
    assert!(
        note.contains("refused to signal process group 0"),
        "{note:?}"
    );
    // A second call must not signal the reaped group again; it reports the
    // note already stored rather than an empty string, so a caller that
    // composes its result late still sees the refusal.
    assert_eq!(
        terminate_registered_child(id),
        note,
        "a reaped child must never be signalled again, but its note is kept"
    );

    deregister_child(id);
}

/// A child registered under a scope that was never swept is not
/// pre-cancelled.
#[cfg(unix)]
#[test]
fn a_child_registered_under_an_uncancelled_scope_starts_uncancelled() {
    use std::{os::unix::process::CommandExt as _, process::Command};

    let child = Command::new("sleep")
        .arg("120")
        .process_group(0)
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
#[cfg(unix)]
#[test]
fn a_child_registered_after_its_scope_was_cancelled_is_terminated() {
    use std::{os::unix::process::CommandExt as _, process::Command};

    let scope = Some(u64::MAX - 11);
    kill_active_children(scope);

    let child = Command::new("sleep")
        .arg("120")
        .process_group(0)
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
        .is_some_and(|entry| !entry.reaped)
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
        reaped: true,
        stop_note: Some(note.clone()),
    });

    assert_eq!(
        terminate_registered_child(id),
        note,
        "a reaped child's stored note must still reach the runner"
    );

    deregister_child(id);
}
