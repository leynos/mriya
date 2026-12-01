//! Behavioural tests for the expiry-tag sweep.

use super::{DEFAULT_SCW_BIN, Janitor, JanitorConfig, JanitorError, scw::decode_server_volumes};
use crate::test_support::{ScriptedRunner, json_servers, json_volumes};

/// Returns a server-detail payload with a local root and a Block Storage cache.
fn expired_server_detail() -> String {
    // The CLI returns the server without the API envelope, with volumes as a
    // list rather than a keyed map.
    String::from(concat!(
        r#"{"id":"srv-expired","Volumes":["#,
        r#"{"id":"vol-root","boot":true,"volume_type":"l_ssd"},"#,
        r#"{"id":"vol-cache","boot":false,"volume_type":"sbs_volume"}]}"#
    ))
}

/// Scripts one successful expired sweep with an expired, a live and an
/// untagged server.
fn script_successful_expired_sweep(runner: &ScriptedRunner) {
    runner.push_output(
        Some(0),
        json_servers(&[
            (
                "srv-expired",
                "fr-par-1",
                &["mriya", "ephemeral", "mriya-expires-100"],
            ),
            (
                "srv-live",
                "fr-par-1",
                &["mriya", "ephemeral", "mriya-expires-9999"],
            ),
            ("srv-other", "fr-par-1", &[]),
        ]),
        "",
    );
    runner.push_output(Some(0), expired_server_detail(), "");
    runner.push_success();
    runner.push_success();
    runner.push_success();
    runner.push_output(Some(0), json_servers(&[]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");
}

/// Asserts the recorded stop, cache detach and server delete order and options.
fn assert_stopped_then_detached_before_delete(runner: &ScriptedRunner) {
    let invocations = runner.invocations();
    let position_of = |needle: &str| {
        invocations
            .iter()
            .position(|call| call.args.iter().any(|arg| arg.to_string_lossy() == needle))
    };
    let stop = position_of("stop").expect("a stop call");
    let detach = position_of("detach-volume").expect("a detach call");
    let delete = position_of("delete").expect("a delete call");
    assert!(
        stop < detach && detach < delete,
        "expected stop, detach, delete order, got {stop}, {detach}, {delete}"
    );
    assert!(
        invocations.get(detach).is_some_and(|call| call
            .args
            .iter()
            .any(|arg| arg.to_string_lossy() == "volume-id=vol-cache")),
        "the cache, not the root, must be detached"
    );
    let delete_call = invocations.get(delete).expect("the delete call");
    for expected in [
        "with-ip=true",
        "with-volumes=all",
        "force-shutdown=true",
        "--wait",
    ] {
        assert!(
            delete_call
                .args
                .iter()
                .any(|arg| arg.to_string_lossy() == expected),
            "delete is missing {expected}"
        );
    }
}

#[test]
fn expired_sweep_detaches_the_cache_before_deleting_the_server() {
    let cfg = JanitorConfig::expired("project", DEFAULT_SCW_BIN)
        .expect("config")
        .with_now_unix_seconds(1_000);
    let runner = ScriptedRunner::new();
    script_successful_expired_sweep(&runner);

    let janitor = Janitor::new(cfg, runner.clone());
    let summary = janitor.sweep().expect("the sweep should succeed");

    assert_eq!(summary.matched_servers, 1);
    assert_eq!(summary.deleted_servers, 1);
    assert_eq!(summary.skipped_servers, 0);
    assert!(!summary.dry_run);
    assert_stopped_then_detached_before_delete(&runner);
}

#[test]
fn expired_sweep_skips_a_server_whose_root_volume_is_excluded() {
    let cfg = JanitorConfig::expired("project", DEFAULT_SCW_BIN)
        .expect("config")
        .with_now_unix_seconds(1_000)
        .with_excluded_volume("vol-root");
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
    runner.push_output(
        Some(0),
        json_servers(&[(
            "srv-expired",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-expires-100"],
        )]),
        "",
    );

    let janitor = Janitor::new(cfg, runner);
    let err = janitor
        .sweep()
        .expect_err("the excluded root must fail the sweep");

    assert!(
        err.to_string().contains("is excluded from deletion"),
        "{err}"
    );
}

#[test]
fn expired_sweep_skips_a_server_whose_cache_cannot_be_detached() {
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
    runner.push_failure(1);
    // post sweep: the server remains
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

    let janitor = Janitor::new(cfg, runner);
    let err = janitor.sweep().expect_err("the sweep must fail");

    match err {
        JanitorError::NotClean {
            resource_ids,
            message,
        } => {
            assert!(resource_ids.iter().any(|id| id.contains("srv-expired")));
            assert!(
                message.contains("could not detach volume vol-cache"),
                "{message}"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn expired_sweep_dry_run_reports_without_deleting() {
    let cfg = JanitorConfig::expired("project", DEFAULT_SCW_BIN)
        .expect("config")
        .with_now_unix_seconds(1_000)
        .with_dry_run(true);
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

    let janitor = Janitor::new(cfg, runner.clone());
    let summary = janitor.sweep().expect("the dry run should succeed");

    assert_eq!(summary.matched_servers, 1);
    assert_eq!(summary.deleted_servers, 0);
    assert!(summary.dry_run);
    assert_eq!(runner.invocations().len(), 1, "a dry run only lists");
}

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
    runner.push_success();
    runner.push_output(Some(0), json_servers(&[]), "");
    runner.push_output(Some(0), json_volumes(&[("vol-root", "fr-par-1", &[])]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");
    // The sweep reclaims the recorded root, but this scripted re-list still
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
fn a_server_detail_without_volumes_is_refused() {
    let result = decode_server_volumes(r#"{"id":"srv-1"}"#);

    let err = result.expect_err("an absent inventory must not read as empty");
    assert!(
        err.to_string().contains("no volumes field"),
        "the error must name the missing field: {err}"
    );
}

#[test]
fn a_wrapped_server_payload_is_decoded_from_its_envelope() {
    let volumes = decode_server_volumes(
        r#"{"server":{"volumes":{"0":{"id":"vol-root","boot":true},"1":{"id":"vol-cache"}}}}"#,
    )
    .expect("the wrapped payload should decode");

    assert_eq!(volumes.root.as_deref(), Some("vol-root"));
    assert_eq!(volumes.non_root, vec![String::from("vol-cache")]);
}

#[test]
fn a_malformed_wrapped_payload_is_rejected_rather_than_read_as_empty() {
    let result = decode_server_volumes(r#"{"server":{"volumes":{"0":{}}}}"#);

    assert!(result.is_err(), "a volume without an id must not decode");
}
