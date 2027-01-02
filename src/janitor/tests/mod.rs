//! Unit tests for the janitor module.

use rstest::rstest;

use super::*;
use crate::test_support::{ScriptedRunner, json_servers, json_volumes};

mod sweep_roots;

#[rstest]
fn janitor_config_builds_test_run_tag() {
    let cfg = JanitorConfig::new("proj", "abc", DEFAULT_SCW_BIN).expect("config should build");
    assert_eq!(cfg.test_run_tag(), "mriya-test-run-abc");
}

#[rstest]
#[case("project_id", " ", "run-1", DEFAULT_SCW_BIN)]
#[case("test_run_id", "proj", " ", DEFAULT_SCW_BIN)]
#[case("scw_bin", "proj", "run-1", "  ")]
fn janitor_config_rejects_blank_fields(
    #[case] expected_field: &str,
    #[case] project_id: &str,
    #[case] test_run_id: &str,
    #[case] scw_bin: &str,
) {
    let err =
        JanitorConfig::new(project_id, test_run_id, scw_bin).expect_err("expected invalid config");
    assert_eq!(
        err,
        JanitorError::InvalidConfig {
            field: expected_field.to_owned()
        }
    );
}

#[rstest]
fn sweep_deletes_only_tagged_resources() {
    let cfg = JanitorConfig::new("project", "run-1", DEFAULT_SCW_BIN).expect("config");
    let runner = ScriptedRunner::new();

    // list servers (pre)
    runner.push_output(
        Some(0),
        json_servers(&[
            (
                "srv-a",
                "fr-par-1",
                &["mriya", "ephemeral", "mriya-test-run-run-1"],
            ),
            ("srv-b", "fr-par-1", &["mriya", "ephemeral"]),
        ]),
        "",
    );
    // delete server srv-a
    runner.push_success();
    // list volumes (pre)
    runner.push_output(
        Some(0),
        json_volumes(&[
            ("vol-a", "fr-par-1", &["mriya-test-run-run-1"]),
            ("vol-b", "fr-par-1", &[]),
        ]),
        "",
    );
    // delete volume vol-a
    runner.push_success();
    // list servers (post)
    runner.push_output(
        Some(0),
        json_servers(&[("srv-b", "fr-par-1", &["mriya", "ephemeral"])]),
        "",
    );
    // list volumes (post)
    runner.push_output(Some(0), json_volumes(&[("vol-b", "fr-par-1", &[])]), "");

    let janitor = Janitor::new(cfg, runner.clone());
    let summary = janitor.sweep().expect("sweep should succeed");
    assert_eq!(
        summary,
        SweepSummary {
            deleted_servers: 1,
            deleted_volumes: 1
        }
    );

    let invocations = runner.invocations();
    let delete_calls = invocations
        .iter()
        .filter(|call| {
            call.args
                .iter()
                .any(|arg| arg.to_string_lossy() == "delete")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        delete_calls.len(),
        2,
        "expected one server + one volume delete"
    );
}

#[rstest]
fn sweep_errors_when_tagged_resources_remain() {
    let cfg = JanitorConfig::new("project", "run-1", DEFAULT_SCW_BIN).expect("config");
    let runner = ScriptedRunner::new();

    // list servers (pre): has one tagged server
    runner.push_output(
        Some(0),
        json_servers(&[(
            "srv-a",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-test-run-run-1"],
        )]),
        "",
    );
    // delete server srv-a fails to remove (but command succeeds)
    runner.push_success();
    // list volumes (pre)
    runner.push_output(Some(0), json_volumes(&[]), "");
    // list servers (post): still present
    runner.push_output(
        Some(0),
        json_servers(&[(
            "srv-a",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-test-run-run-1"],
        )]),
        "",
    );
    // list volumes (post)
    runner.push_output(Some(0), json_volumes(&[]), "");

    let janitor = Janitor::new(cfg, runner);
    let err = janitor.sweep().expect_err("sweep should fail");
    let JanitorError::NotClean { message, .. } = err else {
        panic!("expected NotClean, got {err:?}");
    };
    assert!(
        message.contains("srv-a@fr-par-1"),
        "expected remaining server ID, got: {message}"
    );
}

#[rstest]
fn sweep_surfaces_scw_command_failures() {
    let cfg = JanitorConfig::new("project", "run-1", DEFAULT_SCW_BIN).expect("config");
    let runner = ScriptedRunner::new();

    runner.push_output(Some(2), "", "permission denied");

    let janitor = Janitor::new(cfg, runner);
    let err = janitor.sweep().expect_err("sweep should fail");
    assert!(matches!(err, JanitorError::CommandFailure { .. }));
}

#[rstest]
fn sweep_rejects_truncated_list_stdout_before_json_parsing() {
    let cfg = JanitorConfig::new("project", "run-1", DEFAULT_SCW_BIN).expect("config");
    let runner = ScriptedRunner::new();
    // The tail is valid JSON on its own, so only the truncation check can
    // reject it: parsing it would silently accept an incomplete resource list.
    runner.push_truncated_stdout("{\"servers\":[],\"total_count\":0}");

    let err = Janitor::new(cfg, runner)
        .sweep()
        .expect_err("a truncated list must not be parsed");

    match err {
        JanitorError::CommandFailure {
            status_text,
            stderr,
            ..
        } => {
            assert_eq!(status_text, "truncated");
            assert!(
                stderr.contains("capture limit") && stderr.contains("truncated"),
                "the failure must name the truncation: {stderr}"
            );
        }
        other => panic!("expected CommandFailure, got {other:?}"),
    }
}

#[rstest]
#[case("malformed JSON", "not-json", None)]
#[case(
    "missing resource field",
    "{\"total_count\":0}",
    Some("missing 'servers' field")
)]
#[case(
    "item deserialization error",
    "{\"servers\":[{\"id\":\"srv-a\"}],\"total_count\":1}",
    None
)]
#[case("unexpected JSON shape", "true", Some("unexpected JSON shape"))]
fn sweep_surfaces_parse_failures(
    #[case] scenario: &str,
    #[case] json_output: &str,
    #[case] expected_message_fragment: Option<&str>,
) {
    let cfg = JanitorConfig::new("project", "run-1", DEFAULT_SCW_BIN).expect("config");
    let runner = ScriptedRunner::new();

    runner.push_output(Some(0), json_output, "");

    let janitor = Janitor::new(cfg, runner);
    let err = janitor
        .sweep()
        .expect_err(&format!("sweep should fail for {scenario}"));

    let JanitorError::Parse { message, .. } = err else {
        panic!("expected Parse error for {scenario}, got {err:?}");
    };
    if let Some(fragment) = expected_message_fragment {
        assert!(
            message.contains(fragment),
            "expected message to contain '{fragment}' for {scenario}, got: {message}"
        );
    }
}

#[rstest]
fn sweep_surfaces_runner_failures() {
    let cfg = JanitorConfig::new("project", "run-1", DEFAULT_SCW_BIN).expect("config");
    // ScriptedRunner with no outputs will return an error when sweep attempts to run a command,
    // simulating a runner-level failure.
    let runner = ScriptedRunner::new();

    let janitor = Janitor::new(cfg, runner);
    let err = janitor.sweep().expect_err("sweep should fail");
    assert!(matches!(err, JanitorError::Runner(_)));
}

#[rstest]
fn a_failed_delete_names_the_resource_it_could_not_remove() {
    let cfg = JanitorConfig::new("project", "run-1", DEFAULT_SCW_BIN).expect("config");
    let runner = ScriptedRunner::new();
    runner.push_output(
        Some(0),
        json_servers(&[(
            "srv-a",
            "fr-par-1",
            &["mriya", "ephemeral", "mriya-test-run-run-1"],
        )]),
        "",
    );
    runner.push_output(Some(1), "", "the provider rejected the delete");

    let error = Janitor::new(cfg, runner)
        .sweep()
        .expect_err("a failed delete is not a clean sweep");
    match error {
        JanitorError::DeleteFailed { resource_ids, .. } => {
            assert_eq!(resource_ids, vec![String::from("srv-a@fr-par-1")]);
        }
        other => panic!("expected DeleteFailed, got {other:?}"),
    }
}

/// A tagged server reporting an `l_ssd` root volume at index `"0"`.
const SERVER_WITH_ROOT: &str = concat!(
    r#"{"servers":[{"id":"srv-a","zone":"fr-par-1","#,
    r#""tags":["mriya-test-run-run-1"],"volumes":{"#,
    r#""0":{"id":"vol-root","zone":"fr-par-1","volume_type":"l_ssd"}}}],"#,
    r#""total_count":1}"#,
);

/// The Instances API listing that still holds `vol-root`.
const ROOT_PRESENT: &str =
    r#"{"volumes":[{"id":"vol-root","zone":"fr-par-1","volume_type":"l_ssd"}]}"#;

/// An empty Instances API volume listing.
const NO_INSTANCE_VOLUMES: &str = r#"{"volumes":[]}"#;

#[rstest]
fn sweep_deletes_a_root_volume_the_server_left_behind() {
    let cfg = JanitorConfig::new("project", "run-1", DEFAULT_SCW_BIN).expect("config");
    let runner = ScriptedRunner::new();

    runner.push_output(Some(0), SERVER_WITH_ROOT, "");
    // delete server srv-a
    runner.push_success();
    // delete_recorded_roots: inventory both families, then delete the root.
    runner.push_output(Some(0), ROOT_PRESENT, "");
    runner.push_output(Some(0), json_volumes(&[]), "");
    runner.push_success();
    // remaining_roots: the root is confirmed gone in both families.
    runner.push_output(Some(0), NO_INSTANCE_VOLUMES, "");
    runner.push_output(Some(0), json_volumes(&[]), "");
    // tagged volumes (pre)
    runner.push_output(Some(0), json_volumes(&[]), "");
    // list servers (post), list volumes (post)
    runner.push_output(Some(0), json_servers(&[]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");

    let janitor = Janitor::new(cfg, runner.clone());
    let summary = janitor.sweep().expect("the sweep should succeed");

    assert_eq!(
        summary,
        SweepSummary {
            deleted_servers: 1,
            deleted_volumes: 0,
        }
    );
    assert!(
        runner.invocations().iter().any(|call| {
            call.args
                .iter()
                .any(|arg| arg.to_string_lossy() == "instance")
                && call
                    .args
                    .iter()
                    .any(|arg| arg.to_string_lossy() == "vol-root")
        }),
        "the recorded root must be deleted through the Instances API"
    );
}

#[rstest]
fn sweep_reports_the_first_boot_volume_delete_failure() {
    let cfg = JanitorConfig::new("project", "run-1", DEFAULT_SCW_BIN).expect("config");
    let runner = ScriptedRunner::new();

    runner.push_output(Some(0), SERVER_WITH_ROOT, "");
    // delete server srv-a
    runner.push_success();
    // delete_recorded_roots: the root is present, but its delete is rejected.
    runner.push_output(Some(0), ROOT_PRESENT, "");
    runner.push_output(Some(0), json_volumes(&[]), "");
    runner.push_output(Some(1), "", "the provider rejected the delete");
    // remaining_roots: the root is still present.
    runner.push_output(Some(0), ROOT_PRESENT, "");
    runner.push_output(Some(0), json_volumes(&[]), "");
    // tagged volumes (pre)
    runner.push_output(Some(0), json_volumes(&[]), "");
    // list servers (post), list volumes (post)
    runner.push_output(Some(0), json_servers(&[]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");

    let error = Janitor::new(cfg, runner)
        .sweep()
        .expect_err("a failed root deletion is not a clean sweep");

    assert!(
        matches!(error, JanitorError::CommandFailure { .. }),
        "the first failure must be reported: {error:?}"
    );
}

#[rstest]
fn a_sweep_never_deletes_the_configured_retained_volume() {
    let cfg = JanitorConfig::new("project", "run-1", DEFAULT_SCW_BIN)
        .expect("config")
        .with_excluded_volume("vol-cache");
    let runner = ScriptedRunner::new();
    runner.push_output(Some(0), json_servers(&[]), "");
    runner.push_output(
        Some(0),
        json_volumes(&[
            ("vol-cache", "fr-par-1", &["mriya-test-run-run-1"]),
            ("vol-other", "fr-par-1", &["mriya-test-run-run-1"]),
        ]),
        "",
    );
    runner.push_success();
    runner.push_output(Some(0), json_servers(&[]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");

    Janitor::new(cfg, runner)
        .sweep()
        .expect("the sweep is clean");
}
