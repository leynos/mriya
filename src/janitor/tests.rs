//! Unit tests for the janitor module.

use std::sync::Arc;

use rstest::rstest;

use super::*;
use crate::{
    ProvisioningReporter,
    provisioning::VolumeSkipped,
    test_support::{
        RecordingReporter,
        ReportEvent,
        ScriptedRunner,
        json_servers,
        json_volume_reference_without_id,
        json_volumes,
    },
};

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
    // list all volumes (pre): checked before any deletion
    runner.push_output(
        Some(0),
        json_volumes(&[
            ("vol-a", "fr-par-1", &["mriya-test-run-run-1"]),
            ("vol-b", "fr-par-1", &[]),
        ]),
        "",
    );
    // delete server srv-a
    runner.push_success();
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
    // list all volumes (pre): no attached volumes
    runner.push_output(Some(0), json_volumes(&[]), "");
    // delete server srv-a fails to remove (but command succeeds)
    runner.push_success();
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

#[test]
fn sweep_refuses_a_reference_without_an_id() {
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
    runner.push_output(
        Some(0),
        json_volume_reference_without_id(("vol-a", "fr-par-1")),
        "",
    );

    let err = Janitor::new(cfg, runner.clone())
        .sweep()
        .expect_err("an incomplete reference must stop the sweep");
    assert!(
        matches!(err, JanitorError::AttachmentUnknown { .. }),
        "{err:?}"
    );
    assert!(
        !runner
            .invocations()
            .iter()
            .any(|call| call.args.iter().any(|arg| arg == "delete")),
        "no delete should follow an unknown attachment"
    );
}

/// A server deletion failure names every pre-listed, non-excluded volume too,
/// and stops before deleting any volume.
#[rstest]
fn a_server_delete_failure_names_the_pre_listed_volumes() {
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
    runner.push_output(
        Some(0),
        json_volumes(&[
            ("vol-a", "fr-par-1", &["mriya-test-run-run-1"]),
            ("vol-b", "fr-par-2", &["mriya-test-run-run-1"]),
        ]),
        "",
    );
    runner.push_output(Some(1), "", "the provider rejected the server delete");

    let error = Janitor::new(cfg, runner.clone())
        .sweep()
        .expect_err("a failed server delete is not a clean sweep");
    match error {
        JanitorError::DeleteFailed {
            resource_ids,
            message,
        } => {
            assert_eq!(
                resource_ids,
                vec![
                    String::from("srv-a@fr-par-1"),
                    String::from("vol-a@fr-par-1"),
                    String::from("vol-b@fr-par-2"),
                ]
            );
            assert!(
                message.contains("rejected the server delete"),
                "the server failure must remain the reported cause: {message}"
            );
        }
        other => panic!("expected DeleteFailed, got {other:?}"),
    }
    let delete_calls: Vec<_> = runner
        .invocations()
        .into_iter()
        .filter(|call| call.args.iter().any(|arg| arg == "delete"))
        .collect();
    assert_eq!(
        delete_calls.len(),
        1,
        "no volume deletion may follow a failed server deletion"
    );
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
    // The sweep reads every volume before it deletes anything.
    runner.push_output(Some(0), json_volumes(&[]), "");
    // delete server srv-a fails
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

    let reporter = RecordingReporter::new();
    Janitor::new(cfg, runner)
        .with_reporter(Arc::new(reporter.clone()) as Arc<dyn ProvisioningReporter>)
        .sweep()
        .expect("the sweep is clean");
    let skipped: Vec<_> = reporter
        .events()
        .into_iter()
        .filter_map(|event| match event {
            ReportEvent::VolumeSkipped(skipped) => Some(skipped),
            _ => None,
        })
        .collect();
    assert_eq!(
        skipped,
        vec![VolumeSkipped {
            volume_id: String::from("vol-cache"),
            reason: String::from("excluded_volume_id"),
        }]
    );
}
