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
    SweepSummary,
    expired_tests_support::{
        expired_server_detail,
        queue_empty_servers,
        queue_residual_root_sweep,
    },
};
use crate::test_support::{ScriptedRunner, json_servers, json_volumes};

/// Returns the first two arguments of the scripted call for `action` on
/// `volume_id`, proving which provider API issued the request.
fn volume_call_prefix(runner: &ScriptedRunner, action: &str, volume_id: &str) -> Vec<String> {
    runner
        .invocations()
        .into_iter()
        .find(|call| {
            let args = &call.args;
            args.iter().any(|arg| arg.to_string_lossy() == action)
                && args.iter().any(|arg| arg.to_string_lossy() == volume_id)
        })
        .map(|call| {
            call.args
                .iter()
                .take(2)
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect()
        })
        .expect("the scripted volume invocation")
}

/// Runs a sweep whose expired server has a root at `volume_id` of
/// `volume_type`, with `survivors` left in the local listing after the delete.
fn sweep_with_root(
    volume_id: &str,
    volume_type: &str,
    survivors: &[(&str, &str, &[&str])],
) -> (ScriptedRunner, Result<SweepSummary, JanitorError>) {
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
    runner.push_output(
        Some(0),
        format!(
            r#"{{"id":"srv-expired","Volumes":[{{"id":"{volume_id}","boot":true,"volume_type":"{volume_type}"}}]}}"#
        ),
        "",
    );
    runner.push_success();
    // Tag the root before the server delete.
    runner.push_success();
    runner.push_success();
    queue_empty_servers(&runner);
    // Local listing carries the root when it is a local volume; the Block
    // Storage listing carries it otherwise.
    if volume_type == "l_ssd" {
        runner.push_output(Some(0), json_volumes(&[(volume_id, "fr-par-1", &[])]), "");
        runner.push_output(Some(0), json_volumes(&[]), "");
    } else {
        runner.push_output(Some(0), json_volumes(&[]), "");
        runner.push_output(Some(0), json_volumes(&[(volume_id, "fr-par-1", &[])]), "");
    }
    runner.push_success();
    if volume_type == "l_ssd" {
        runner.push_output(Some(0), json_volumes(survivors), "");
        runner.push_output(Some(0), json_volumes(&[]), "");
    } else {
        runner.push_output(Some(0), json_volumes(&[]), "");
        runner.push_output(Some(0), json_volumes(survivors), "");
    }
    let result = Janitor::new(cfg, runner.clone()).sweep();
    (runner, result)
}

/// Sweeps a server whose root survives the delete and returns the error.
fn residual_sweep_error(run: Option<&str>) -> JanitorError {
    let runner = ScriptedRunner::new();
    queue_residual_root_sweep(&runner, run, "vol-root", &[("vol-root", "fr-par-1", &[])]);
    let cfg = JanitorConfig::expired("project", DEFAULT_SCW_BIN)
        .expect("config")
        .with_now_unix_seconds(1_000);
    Janitor::new(cfg, runner)
        .sweep()
        .expect_err("a residual root must fail")
}

#[test]
fn expired_sweep_fails_when_a_root_volume_survives() {
    let err = residual_sweep_error(None);

    assert!(matches!(err, JanitorError::NotClean { .. }), "{err:?}");
    assert!(err.to_string().contains("vol-root"), "{err}");
}

#[test]
fn a_residual_root_is_deleted_by_the_sweep_that_discovered_it() {
    let runner = ScriptedRunner::new();
    queue_residual_root_sweep(&runner, None, "vol-root", &[]);
    let cfg = JanitorConfig::expired("project", DEFAULT_SCW_BIN)
        .expect("config")
        .with_now_unix_seconds(1_000);

    let summary = Janitor::new(cfg, runner.clone())
        .sweep()
        .expect("the reclaimed sweep should succeed");

    assert_eq!(summary.deleted_servers, 1);
    assert_eq!(
        volume_call_prefix(&runner, "delete", "vol-root"),
        vec!["instance", "volume"],
        "a local root is deleted through the instance volume API"
    );
}

#[test]
fn a_block_storage_root_is_tagged_and_deleted_through_the_block_volume_api() {
    let (runner, result) = sweep_with_root("vol-block-root", "sbs_volume", &[]);
    result.expect("the block-root sweep should succeed");

    assert_eq!(
        volume_call_prefix(&runner, "update", "vol-block-root"),
        vec!["block", "volume"]
    );
    assert_eq!(
        volume_call_prefix(&runner, "delete", "vol-block-root"),
        vec!["block", "volume"]
    );
}

#[test]
fn a_residual_root_names_the_run_that_owned_it() {
    let err = residual_sweep_error(Some("run-9"));

    assert!(
        err.to_string().contains("(run run-9)"),
        "the residual must name the owning run: {err}"
    );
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
    runner.push_output(Some(0), expired_server_detail(), "");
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
