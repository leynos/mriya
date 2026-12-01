//! Residual-root and orphan-volume tests for the expiry sweep.
//!
//! A root that outlives its server is the case the sweep cannot discover
//! through the server again, so these tests prove it is reclaimed by the
//! identifier observed before deletion and stays discoverable when it is not.

use super::{
    DEFAULT_SCW_BIN,
    Janitor,
    JanitorConfig,
    JanitorError,
    expired_tests_support::expired_server_detail,
};
use crate::test_support::{ScriptedRunner, json_servers, json_volumes};

#[test]
fn expired_sweep_fails_when_a_root_volume_survives() {
    let cfg = JanitorConfig::expired("project", DEFAULT_SCW_BIN)
        .expect("config")
        .with_now_unix_seconds(1_000);
    let runner = ScriptedRunner::new();

    runner.push_output(
        Some(0),
        json_servers(&[(
            "srv-expired",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100"],
        )]),
        "",
    );
    runner.push_output(Some(0), expired_server_detail(), "");
    runner.push_success();
    runner.push_success();
    // Tag the root before the server delete.
    runner.push_success();
    runner.push_success();
    runner.push_output(Some(0), json_servers(&[]), "");
    runner.push_output(Some(0), json_volumes(&[("vol-root", "fr-par-1", &[])]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");
    // The sweep deletes the recorded root, but this scripted re-list still
    // reports it, so the residual is not clean.
    runner.push_success();
    runner.push_output(Some(0), json_volumes(&[("vol-root", "fr-par-1", &[])]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");

    let janitor = Janitor::new(cfg, runner);
    let err = janitor.sweep().expect_err("a residual root must fail");

    assert!(matches!(err, JanitorError::NotClean { .. }), "{err:?}");
    assert!(err.to_string().contains("vol-root"), "{err}");
}

#[test]
fn a_residual_root_is_deleted_by_the_sweep_that_discovered_it() {
    let cfg = JanitorConfig::expired("project", DEFAULT_SCW_BIN)
        .expect("config")
        .with_now_unix_seconds(1_000);
    let runner = ScriptedRunner::new();
    runner.push_output(
        Some(0),
        json_servers(&[(
            "srv-expired",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100"],
        )]),
        "",
    );
    runner.push_output(Some(0), expired_server_detail(), "");
    runner.push_success();
    runner.push_success();
    // Tag the root before the server delete.
    runner.push_success();
    runner.push_success();
    runner.push_output(Some(0), json_servers(&[]), "");
    runner.push_output(Some(0), json_volumes(&[("vol-root", "fr-par-1", &[])]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");
    runner.push_success();
    runner.push_output(Some(0), json_volumes(&[]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");

    let janitor = Janitor::new(cfg, runner.clone());
    let summary = janitor.sweep().expect("the reclaimed sweep should succeed");

    assert_eq!(summary.deleted_servers, 1);
    assert!(
        runner.invocations().iter().any(|call| call
            .args
            .iter()
            .any(|arg| arg.to_string_lossy() == "vol-root")),
        "the residual root must be deleted by its observed identifier"
    );
}

#[test]
fn a_residual_root_names_the_run_that_owned_it() {
    let cfg = JanitorConfig::expired("project", DEFAULT_SCW_BIN)
        .expect("config")
        .with_now_unix_seconds(1_000);
    let runner = ScriptedRunner::new();
    runner.push_output(
        Some(0),
        json_servers(&[(
            "srv-expired",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100", "mriya-run-run-9"],
        )]),
        "",
    );
    runner.push_output(Some(0), expired_server_detail(), "");
    runner.push_success();
    runner.push_success();
    // Tag the root before the server delete.
    runner.push_success();
    runner.push_success();
    runner.push_output(Some(0), json_servers(&[]), "");
    runner.push_output(Some(0), json_volumes(&[("vol-root", "fr-par-1", &[])]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");
    runner.push_success();
    runner.push_output(Some(0), json_volumes(&[("vol-root", "fr-par-1", &[])]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");

    let janitor = Janitor::new(cfg, runner);
    let err = janitor.sweep().expect_err("a residual root must fail");

    assert!(
        err.to_string().contains("(run run-9)"),
        "the residual must name the owning run: {err}"
    );
}

#[test]
fn a_tag_failure_skips_the_server_instead_of_losing_the_root() {
    let cfg = JanitorConfig::expired("project", DEFAULT_SCW_BIN)
        .expect("config")
        .with_now_unix_seconds(1_000);
    let runner = ScriptedRunner::new();
    runner.push_output(
        Some(0),
        json_servers(&[(
            "srv-expired",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100"],
        )]),
        "",
    );
    runner.push_output(Some(0), expired_server_detail(), "");
    runner.push_success();
    runner.push_success();
    runner.push_failure(1);
    runner.push_output(
        Some(0),
        json_servers(&[(
            "srv-expired",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100"],
        )]),
        "",
    );
    runner.push_output(Some(0), json_volumes(&[]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");

    let janitor = Janitor::new(cfg, runner.clone());
    let err = janitor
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
    let cfg = JanitorConfig::expired("project", DEFAULT_SCW_BIN)
        .expect("config")
        .with_now_unix_seconds(1_000);
    let runner = ScriptedRunner::new();
    // First sweep: the root tag fails, so the server is skipped.
    runner.push_output(
        Some(0),
        json_servers(&[(
            "srv-expired",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100"],
        )]),
        "",
    );
    runner.push_output(Some(0), expired_server_detail(), "");
    runner.push_success();
    runner.push_success();
    runner.push_failure(1);
    runner.push_output(
        Some(0),
        json_servers(&[(
            "srv-expired",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100"],
        )]),
        "",
    );
    runner.push_output(Some(0), json_volumes(&[]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");
    // Second sweep: the same server is still tagged and is deleted.
    runner.push_output(
        Some(0),
        json_servers(&[(
            "srv-expired",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100"],
        )]),
        "",
    );
    runner.push_output(Some(0), expired_server_detail(), "");
    runner.push_success();
    runner.push_success();
    runner.push_success();
    runner.push_success();
    runner.push_output(Some(0), json_servers(&[]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");

    let janitor = Janitor::new(cfg, runner);
    let first = janitor.sweep();
    assert!(
        first.is_err(),
        "the first sweep must report the tag failure"
    );
    let second = janitor.sweep().expect("the second sweep should succeed");
    assert_eq!(second.deleted_servers, 1);
}

#[test]
fn an_excluded_tagged_volume_is_never_reclaimed() {
    let cfg = JanitorConfig::expired("project", DEFAULT_SCW_BIN)
        .expect("config")
        .with_now_unix_seconds(1_000)
        .with_excluded_volume("vol-protected");
    let runner = ScriptedRunner::new();
    runner.push_output(Some(0), json_servers(&[]), "");
    runner.push_output(Some(0), json_servers(&[]), "");
    runner.push_output(
        Some(0),
        json_volumes(&[(
            "vol-protected",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100"],
        )]),
        "",
    );
    runner.push_output(Some(0), json_volumes(&[]), "");

    let janitor = Janitor::new(cfg, runner.clone());
    let summary = janitor.sweep().expect("the excluded volume must not fail");

    assert_eq!(summary.matched_volumes, 0);
    assert!(
        !runner.invocations().iter().any(|call| call
            .args
            .iter()
            .any(|arg| arg.to_string_lossy() == "delete")),
        "the excluded volume must not receive a delete request"
    );
}

#[test]
fn a_tagged_orphan_volume_is_reclaimed_by_a_later_sweep() {
    let cfg = JanitorConfig::expired("project", DEFAULT_SCW_BIN)
        .expect("config")
        .with_now_unix_seconds(1_000);
    let runner = ScriptedRunner::new();
    runner.push_output(Some(0), json_servers(&[]), "");
    runner.push_output(Some(0), json_servers(&[]), "");
    runner.push_output(
        Some(0),
        json_volumes(&[(
            "vol-orphan",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100", "mriya-run-run-9"],
        )]),
        "",
    );
    runner.push_output(Some(0), json_volumes(&[]), "");
    runner.push_success();
    runner.push_output(Some(0), json_volumes(&[]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");

    let janitor = Janitor::new(cfg, runner.clone());
    janitor
        .sweep()
        .expect("a later sweep should reclaim the tagged orphan");

    assert!(
        runner.invocations().iter().any(|call| call
            .args
            .iter()
            .any(|arg| arg.to_string_lossy() == "vol-orphan")),
        "the tagged orphan must be deleted by the later sweep"
    );
}

#[test]
fn a_skipped_server_never_has_its_root_volume_deleted() {
    let cfg = JanitorConfig::expired("project", DEFAULT_SCW_BIN)
        .expect("config")
        .with_now_unix_seconds(1_000);
    let runner = ScriptedRunner::new();
    runner.push_output(
        Some(0),
        json_servers(&[(
            "srv-expired",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100"],
        )]),
        "",
    );
    runner.push_output(Some(0), expired_server_detail(), "");
    runner.push_failure(1);
    runner.push_output(
        Some(0),
        json_servers(&[(
            "srv-expired",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100"],
        )]),
        "",
    );
    runner.push_output(Some(0), json_volumes(&[]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");

    let janitor = Janitor::new(cfg, runner.clone());
    let err = janitor.sweep().expect_err("the stopped server must fail");

    assert!(matches!(err, JanitorError::NotClean { .. }), "{err:?}");
    assert!(
        !runner.invocations().iter().any(|call| {
            call.args
                .iter()
                .any(|arg| arg.to_string_lossy() == "delete")
                && call
                    .args
                    .iter()
                    .any(|arg| arg.to_string_lossy() == "volume")
        }),
        "a server that could not be stopped must keep its boot volume: {:?}",
        runner.invocations()
    );
}
