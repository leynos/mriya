//! Retry and surviving-server tests for the expiry sweep.
//!
//! Tagging happens before deletion, so these tests prove a root is only
//! reclaimed once no surviving server still lists it, and that a later sweep
//! picks the work up after a failed or interrupted first one.

use super::{
    DEFAULT_SCW_BIN,
    Janitor,
    JanitorConfig,
    JanitorError,
    expired_tests_support::{
        queue_detail,
        queue_empty_servers,
        queue_expired_server,
        queue_expired_server_in_state,
        queue_no_volumes,
        queue_successes,
        queue_volumes,
    },
};
use crate::test_support::ScriptedRunner;

/// Builds a janitor whose sweep time is fixed.
fn janitor(runner: &ScriptedRunner) -> Janitor<ScriptedRunner> {
    let cfg = JanitorConfig::expired("project", DEFAULT_SCW_BIN)
        .expect("config")
        .with_now_unix_seconds(1_000);
    Janitor::new(cfg, runner.clone())
}

#[test]
fn a_tag_failure_skips_the_server_instead_of_losing_the_root() {
    let runner = ScriptedRunner::new();
    queue_expired_server(&runner, None);
    queue_detail(&runner);
    queue_successes(&runner, 2);
    runner.push_failure(1);
    queue_expired_server(&runner, None);
    queue_detail(&runner);
    queue_no_volumes(&runner);

    let err = janitor(&runner)
        .sweep()
        .expect_err("the tag failure must fail the sweep");

    assert!(
        err.to_string().contains("could not tag root volume"),
        "{err}"
    );
    assert!(
        !runner.invocations().iter().any(|call| call
            .args
            .iter()
            .any(|arg| arg.to_string_lossy() == "delete")),
        "the server must not be deleted before its root is attributed"
    );
}

#[test]
fn a_second_sweep_deletes_a_server_whose_root_could_not_be_tagged() {
    let runner = ScriptedRunner::new();
    queue_expired_server(&runner, None);
    queue_detail(&runner);
    queue_successes(&runner, 2);
    runner.push_failure(1);
    queue_expired_server(&runner, None);
    queue_detail(&runner);
    queue_no_volumes(&runner);
    queue_expired_server(&runner, None);
    queue_detail(&runner);
    queue_successes(&runner, 4);
    queue_empty_servers(&runner);
    queue_no_volumes(&runner);

    let janitor = janitor(&runner);
    assert!(
        janitor.sweep().is_err(),
        "the first sweep must report the tag failure"
    );
    let second = janitor.sweep().expect("the second sweep should succeed");

    assert_eq!(second.deleted_servers, 1);
}

#[rstest::rstest]
#[case::tag_failure(true)]
#[case::delete_reported_success(false)]
fn a_root_is_not_reclaimed_while_its_server_remains(#[case] tag_fails: bool) {
    let runner = ScriptedRunner::new();
    queue_expired_server(&runner, None);
    queue_detail(&runner);
    queue_successes(&runner, if tag_fails { 3 } else { 4 });
    if tag_fails {
        runner.push_failure(1);
    }
    queue_expired_server(&runner, None);
    queue_detail(&runner);
    queue_volumes(&runner, &[("vol-root", "fr-par-1", &[])]);
    queue_volumes(&runner, &[]);

    let err = janitor(&runner)
        .sweep()
        .expect_err("the surviving server must fail the sweep");

    assert!(matches!(err, JanitorError::NotClean { .. }), "{err:?}");
    assert!(
        !deletes_volume(&runner),
        "a root attached to a surviving server must not be deleted: {:?}",
        runner.invocations()
    );
}

#[test]
fn an_unrelated_orphan_is_reclaimed_while_a_server_survives() {
    let runner = ScriptedRunner::new();
    queue_expired_server(&runner, None);
    queue_detail(&runner);
    runner.push_success();
    runner.push_failure(1);
    queue_expired_server(&runner, None);
    queue_detail(&runner);
    queue_volumes(
        &runner,
        &[(
            "vol-orphan",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100"],
        )],
    );
    queue_volumes(&runner, &[]);
    runner.push_success();
    queue_no_volumes(&runner);

    let err = janitor(&runner)
        .sweep()
        .expect_err("the surviving server must fail");

    assert!(err.to_string().contains("srv-expired"), "{err}");
    assert!(
        runner.invocations().iter().any(|call| call
            .args
            .iter()
            .any(|arg| arg.to_string_lossy() == "vol-orphan")),
        "the unrelated orphan must still be reclaimed: {:?}",
        runner.invocations()
    );
}

#[test]
fn an_orphan_attached_to_a_surviving_server_is_not_reclaimed() {
    let runner = ScriptedRunner::new();
    queue_expired_server(&runner, None);
    queue_detail(&runner);
    runner.push_success();
    runner.push_failure(1);
    queue_expired_server(&runner, None);
    queue_detail(&runner);
    queue_volumes(
        &runner,
        &[(
            "vol-root",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100"],
        )],
    );
    queue_volumes(&runner, &[]);
    queue_no_volumes(&runner);

    let err = janitor(&runner)
        .sweep()
        .expect_err("the surviving server must fail");

    assert!(matches!(err, JanitorError::NotClean { .. }), "{err:?}");
    assert!(
        !deletes_volume(&runner),
        "an attached root must not be deleted: {:?}",
        runner.invocations()
    );
}

#[test]
fn an_orphan_attached_to_an_untagged_server_is_not_reclaimed() {
    let runner = ScriptedRunner::new();
    // The only server carries no Mriya tag, so nothing is deleted.
    runner.push_output(
        Some(0),
        crate::test_support::json_servers(&[("srv-live", "fr-par-1", &[])]),
        "",
    );
    runner.push_output(
        Some(0),
        crate::test_support::json_servers(&[("srv-live", "fr-par-1", &[])]),
        "",
    );
    queue_detail(&runner);
    queue_volumes(
        &runner,
        &[
            (
                "vol-root",
                "fr-par-1",
                &["mriya", "ephemeral", "mriya-expires-100"],
            ),
            (
                "vol-orphan",
                "fr-par-1",
                &["mriya", "ephemeral", "mriya-expires-100"],
            ),
        ],
    );
    queue_volumes(&runner, &[]);
    runner.push_success();
    queue_no_volumes(&runner);

    let summary = janitor(&runner)
        .sweep()
        .expect("the unrelated orphan should be reclaimed");

    assert_eq!(summary.matched_volumes, 1);
    assert_eq!(summary.deleted_volumes, 1);
    assert!(
        !runner.invocations().iter().any(|call| call
            .args
            .iter()
            .any(|arg| arg.to_string_lossy() == "vol-root")
            && call
                .args
                .iter()
                .any(|arg| arg.to_string_lossy() == "delete")),
        "a volume attached to an untagged server must not be deleted: {:?}",
        runner.invocations()
    );
}

#[test]
fn an_unreadable_attachment_inventory_fails_the_sweep() {
    let runner = ScriptedRunner::new();
    queue_empty_servers(&runner);
    runner.push_output(
        Some(0),
        crate::test_support::json_servers(&[("srv-live", "fr-par-1", &[])]),
        "",
    );
    runner.push_failure(1);
    queue_volumes(
        &runner,
        &[(
            "vol-orphan",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100"],
        )],
    );
    queue_volumes(&runner, &[]);

    let err = janitor(&runner)
        .sweep()
        .expect_err("an unreadable inventory must fail the sweep");

    assert!(
        err.to_string().contains("could not read attached volumes"),
        "{err}"
    );
    assert!(
        !deletes_volume(&runner),
        "no volume may be deleted while an inventory is unknown: {:?}",
        runner.invocations()
    );
}

#[test]
fn a_later_sweep_reports_the_owner_from_the_volume_tag() {
    let runner = ScriptedRunner::new();
    queue_empty_servers(&runner);
    queue_empty_servers(&runner);
    queue_volumes(
        &runner,
        &[(
            "vol-orphan",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100", "mriya-run-run-7"],
        )],
    );
    queue_volumes(&runner, &[]);
    runner.push_failure(1);
    queue_volumes(
        &runner,
        &[(
            "vol-orphan",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100", "mriya-run-run-7"],
        )],
    );
    queue_volumes(&runner, &[]);

    let err = janitor(&runner)
        .sweep()
        .expect_err("the failed delete must fail");

    assert!(
        err.to_string().contains("(run run-7)"),
        "the owner must come from the volume tag: {err}"
    );
}

#[test]
fn a_later_sweep_reclaims_the_root_after_the_server_disappears() {
    let runner = ScriptedRunner::new();
    queue_expired_server(&runner, Some("run-9"));
    queue_detail(&runner);
    queue_successes(&runner, 3);
    runner.push_failure(1);
    queue_expired_server(&runner, None);
    queue_detail(&runner);
    queue_no_volumes(&runner);
    queue_empty_servers(&runner);
    queue_empty_servers(&runner);
    queue_volumes(
        &runner,
        &[(
            "vol-root",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100", "mriya-run-run-9"],
        )],
    );
    queue_volumes(&runner, &[]);
    runner.push_success();
    queue_no_volumes(&runner);

    let janitor = janitor(&runner);
    assert!(
        janitor.sweep().is_err(),
        "the first sweep must report the delete failure"
    );
    let second = janitor
        .sweep()
        .expect("the later sweep should reclaim the root");

    assert_eq!(second.deleted_volumes, 1);
}

#[test]
fn an_already_stopped_server_is_not_stopped_again() {
    let runner = ScriptedRunner::new();
    queue_expired_server_in_state(&runner, None, Some("stopped"));
    queue_detail(&runner);
    // No response is queued for a stop: if the sweep tried one, it would
    // consume the detach response and fail instead of deleting the server.
    queue_successes(&runner, 3);
    queue_empty_servers(&runner);
    queue_no_volumes(&runner);

    let summary = janitor(&runner)
        .sweep()
        .expect("the already-stopped server should be cleaned up");

    assert_eq!(summary.deleted_servers, 1);
    assert!(
        !runner
            .invocations()
            .iter()
            .any(|call| call.args.iter().any(|arg| arg.to_string_lossy() == "stop")),
        "a stopped server must not receive another stop: {:?}",
        runner.invocations()
    );
}

/// Reports whether any invocation deleted a volume.
fn deletes_volume(runner: &ScriptedRunner) -> bool {
    runner.invocations().iter().any(|call| {
        call.args
            .iter()
            .any(|arg| arg.to_string_lossy() == "volume")
            && call
                .args
                .iter()
                .any(|arg| arg.to_string_lossy() == "delete")
    })
}
