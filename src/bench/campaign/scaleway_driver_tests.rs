//! Tests for the driver's record-building half that need no provider.

use std::sync::Arc;

use cap_std::{ambient_authority, fs::PermissionsExt as _, fs_utf8::Dir};

use super::{
    super::{scaleway_measure::Measurement, scaleway_probe::PartialContext},
    *,
};
use crate::{
    bench::{
        lifecycle::RecordingSink,
        record::{Record, RunRecord, TreePin, parse_line},
    },
    sync::RemoteCommandOutput,
};

/// Returns a driver built from fixed configuration.
pub(super) fn test_driver() -> ScalewayDriver {
    ScalewayDriver {
        config: ScalewayConfig {
            access_key: None,
            secret_key: String::from("dummy"),
            default_organization_id: None,
            default_project_id: String::from("proj"),
            default_zone: String::from("fr-par-1"),
            default_instance_type: String::from("DEV1-S"),
            default_image: String::from("ubuntu"),
            default_architecture: String::from("x86_64"),
            default_volume_id: None,
            boot_volume_type: None,
            boot_volume_size_gb: None,
            cloud_init_user_data: None,
            cloud_init_user_data_file: None,
        },
        sync_config: SyncConfig {
            rsync_bin: String::from("rsync"),
            ssh_bin: String::from("ssh"),
            ssh_user: String::from("root"),
            remote_path: String::from("/home/ubuntu/project"),
            ssh_batch_mode: true,
            ssh_strict_host_key_checking: false,
            ssh_known_hosts_file: String::from("/dev/null"),
            ssh_identity_file: None,
            volume_mount_path: String::from("/mriya"),
            route_build_caches: true,
            create_cache_directories: true,
        },
        scw_bin: String::from("scw"),
    }
}

/// Returns a planned attempt for the driver's request-building tests.
pub(super) fn test_attempt() -> PlannedAttempt {
    PlannedAttempt {
        workload_id: String::from("cold-build"),
        repetition: 1,
        role: crate::bench::record::RunRole::Timed,
        provider: String::from("scaleway"),
        product: String::from("DEV1-S"),
        planned_lifetime_nanos: 60_000_000_000,
        estimated_micros: 1,
    }
}

#[test]
fn the_driver_serves_scaleway() {
    assert_eq!(test_driver().provider(), "scaleway");
}

#[test]
fn a_request_uses_the_attempt_product_and_the_configured_zone() {
    let driver = test_driver();
    let request = driver
        .request("campaign", &test_attempt())
        .expect("the request builds");
    assert_eq!(request.instance_type, "DEV1-S");
    assert_eq!(request.zone, "fr-par-1");
    assert_eq!(request.project_id, "proj");
}

#[test]
fn the_debug_output_names_the_zone_and_product() {
    let text = format!("{:?}", test_driver());
    assert!(text.contains("fr-par-1"), "{text}");
    assert!(text.contains("DEV1-S"), "{text}");
}

/// Writes an executable `scw` stand-in and returns its temporary directory and path.
fn scw_script(body: &str) -> (tempfile::TempDir, Dir, String) {
    let temporary = tempfile::TempDir::new().expect("temporary directory");
    let root = camino::Utf8PathBuf::from_path_buf(temporary.path().to_path_buf())
        .expect("temporary path is UTF-8");
    let directory =
        Dir::open_ambient_dir(&root, ambient_authority()).expect("temporary directory opens");
    directory.write("scw", body).expect("script writes");
    directory
        .set_permissions("scw", cap_std::fs::Permissions::from_mode(0o755))
        .expect("script is executable");
    (temporary, directory, root.join("scw").into_string())
}

/// Builds a driver using `body` as its `scw` binary.
pub(super) fn driver_with_scw(body: &str) -> (tempfile::TempDir, ScalewayDriver) {
    let (temporary, _, path) = scw_script(body);
    let mut driver = test_driver();
    driver.scw_bin = path;
    (temporary, driver)
}

pub(super) const CLEAN_SWEEP_SCRIPT: &str = r#"#!/bin/sh
case "$*" in
  *"server list"*) printf '{"servers":[]}' ;;
  *"volume list"*) printf '{"volumes":[]}' ;;
  *) printf '[]' ;;
esac
"#;

/// Sweep script reporting one campaign-tagged server, one tagged retained
/// volume, and one tagged disposable volume, while recording every invocation
/// it receives in its own directory's `sweep-calls.log` file.
///
/// Deletions drop the matching item from later listings so the janitor's
/// final verification observes a clean project.
pub(super) const SWEEP_EXCLUSION_SCRIPT: &str = r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/sweep-calls.log"
case "$*" in
  *"instance server list"*)
    if [ -f "$dir/srv-deleted" ]; then printf '{"servers":[]}' ; else printf '{"servers":[{"id":"srv-1","zone":"fr-par-1","tags":["mriya-test-run-campaign"],"volumes":{}}]}' ; fi ;;
  *"block volume list"*)
    if [ -f "$dir/vol-deleted" ]; then printf '{"volumes":[{"id":"vol-keep","zone":"fr-par-1","type":"l_ssd","tags":["mriya-test-run-campaign"]}]}' ; else printf '{"volumes":[{"id":"vol-keep","zone":"fr-par-1","type":"l_ssd","tags":["mriya-test-run-campaign"]},{"id":"vol-disposable","zone":"fr-par-1","type":"l_ssd","tags":["mriya-test-run-campaign"]}]}' ; fi ;;
  *"instance volume list"*) printf '{"volumes":[]}' ;;
  *"server delete"*) : > "$dir/srv-deleted"; exit 0 ;;
  *"block volume delete vol-disposable"*) : > "$dir/vol-deleted"; exit 0 ;;
  *"delete"*) exit 0 ;;
  *) printf '[]' ;;
esac
"#;

pub(super) const RESIDUAL_SWEEP_SCRIPT: &str = r#"#!/bin/sh
case "$*" in
  *"server list"*) printf '{"servers":[{"id":"srv-1","zone":"fr-par-1","tags":["mriya-test-run-campaign"]}]}' ;;
  *"volume list"*) printf '{"volumes":[]}' ;;
  *) printf '[]' ;;
esac
"#;

pub(super) const FAILING_DELETE_SCRIPT: &str = r#"#!/bin/sh
case "$*" in
  *"server delete"*) exit 1 ;;
  *"server list"*) printf '{"servers":[{"id":"srv-1","zone":"fr-par-1","tags":["mriya-test-run-campaign"]}]}' ;;
  *"volume list"*) printf '{"volumes":[]}' ;;
  *) printf '[]' ;;
esac
"#;

pub(super) const FAILING_SWEEP_SCRIPT: &str = "#!/bin/sh\nexit 2\n";

pub(super) fn fixture_run() -> RunRecord {
    let line = include_str!("../fixtures/valid-campaign.jsonl")
        .lines()
        .nth(1)
        .expect("the fixture has a run line");
    match parse_line(line).expect("the run line parses") {
        Record::Run(run) => *run,
        _ => panic!("the second fixture line must be a run record"),
    }
}

pub(super) fn measurement(probe_stdout: &str) -> Measurement {
    Measurement {
        tree: TreePin {
            remote: String::new(),
            commit: String::from("abc"),
            tree_digest: String::from("def"),
            dirty: false,
            size_bytes: 1,
            file_count: 1,
        },
        command: vec![String::from("true")],
        total_nanos: 5,
        probe_stdout: probe_stdout.to_owned(),
        output: RemoteCommandOutput {
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        },
        observations: Vec::new(),
        resource_ids: vec![String::from("srv-1")],
    }
}

#[test]
fn read_probe_reports_a_partial_failure_for_unreadable_output() {
    let attempt = test_attempt();
    let request = test_driver()
        .request("campaign", &attempt)
        .expect("request builds");
    let measured = measurement("not a probe");
    let run_id = String::from("campaign/scaleway/DEV1-S/cold-build/1");
    let context = PartialContext {
        campaign_id: "campaign",
        run_id: &run_id,
        attempt: &attempt,
        request: &request,
        measured: &measured,
    };

    let failure = ScalewayDriver::read_probe(context).expect_err("unreadable probe fails");

    assert!(
        failure
            .reason
            .contains("pre-workload probe could not be read"),
        "{}",
        failure.reason
    );
    assert_eq!(failure.resource_ids, vec![String::from("srv-1")]);
    assert!(failure.allocation_uncertain);
    let partial = failure.partial.expect("partial record");
    assert_eq!(partial.reason, "the pre-workload probe could not be read");
    assert_eq!(partial.resource_ids, vec![String::from("srv-1")]);
    assert_eq!(partial.run_id, run_id);
}

#[test]
fn read_probe_parses_a_complete_probe() {
    let attempt = test_attempt();
    let request = test_driver()
        .request("campaign", &attempt)
        .expect("request builds");
    let probe = "arch=x86_64\ncpu=4\nmem=1024\ndisk=2048\ncache_mounted=0\ncache_bytes=0\ncache_total_bytes=0\ncache_entries=0\ncache_digest=absent\nrustc=rustc 1.0\ncargo=cargo 1.0\n";
    let measured = measurement(probe);
    let run_id = String::from("run");
    let context = PartialContext {
        campaign_id: "campaign",
        run_id: &run_id,
        attempt: &attempt,
        request: &request,
        measured: &measured,
    };

    let report = ScalewayDriver::read_probe(context).expect("the probe parses");

    assert_eq!(report.cpu_count, 4);
}

#[test]
fn backend_with_a_lifecycle_sink_builds_and_rejects_invalid_configuration() {
    let driver = test_driver();
    let sink = Arc::new(RecordingSink::default());
    let backend = driver
        .backend("campaign", Some(sink))
        .expect("the backend builds with a sink");
    assert!(backend.run_control().is_none());

    let mut invalid = test_driver();
    invalid.config.default_instance_type = String::new();
    let Err(error) = invalid.backend("campaign", None) else {
        panic!("an invalid configuration cannot build a backend");
    };
    assert!(error.starts_with("backend:"), "{error}");
}

#[test]
fn request_maps_a_default_request_failure() {
    let mut driver = test_driver();
    driver.config.boot_volume_type = Some(String::from("b_ssd"));
    let error = driver
        .request("campaign", &test_attempt())
        .expect_err("invalid boot storage fails the request");
    assert!(error.starts_with("default request:"), "{error}");
}

#[test]
fn teardown_capability_reports_the_inventory_limit() {
    let capability = test_driver().teardown_capability();
    assert!(
        matches!(capability, TeardownCapability::NotReconcilable { .. }),
        "{capability:?}"
    );
}

#[test]
fn a_clean_sweep_reports_no_residual_resources() {
    let (_temporary, driver) = driver_with_scw(CLEAN_SWEEP_SCRIPT);
    let report = driver.sweep("campaign").expect("a clean sweep succeeds");
    assert!(report.residual_ids.is_empty(), "{report:?}");
}

#[test]
fn a_sweep_with_a_failed_delete_names_the_residual() {
    let (_temporary, driver) = driver_with_scw(FAILING_DELETE_SCRIPT);
    let report = driver
        .sweep("campaign")
        .expect("DeleteFailed maps to a report");
    assert_eq!(report.residual_ids, vec![String::from("srv-1@fr-par-1")]);
}

#[test]
fn a_sweep_that_cannot_delete_everything_returns_an_error() {
    let (_temporary, driver) = driver_with_scw(FAILING_SWEEP_SCRIPT);
    let error = driver
        .sweep("campaign")
        .expect_err("a failed command is an error");
    assert!(error.contains("exited with status"), "{error}");
}

#[test]
fn a_sweep_excludes_the_configured_volume() {
    let (_temporary, directory, path) = scw_script(SWEEP_EXCLUSION_SCRIPT);
    let mut driver = test_driver();
    driver.scw_bin = path;
    driver.config.default_volume_id = Some(String::from("vol-keep"));
    let report = driver.sweep("campaign").expect("a clean sweep succeeds");
    assert!(report.residual_ids.is_empty(), "{report:?}");
    let calls = directory
        .read_to_string("sweep-calls.log")
        .expect("the sweep invocation log reads");
    assert!(
        calls.contains("block volume delete vol-disposable"),
        "the disposable tagged volume must be deleted: {calls}"
    );
    assert!(
        !calls.contains("vol-keep"),
        "the configured volume must never be touched: {calls}"
    );
}

#[test]
fn pre_sweep_and_clean_teardown_use_the_sweep() {
    let (_temporary, driver) = driver_with_scw(CLEAN_SWEEP_SCRIPT);
    let pre = driver.pre_sweep("campaign").expect("pre-sweep succeeds");
    assert!(pre.residual_ids.is_empty(), "{pre:?}");
    let attempt = test_attempt();
    let run = fixture_run();
    let report = driver
        .verify_teardown("campaign", &attempt, &run)
        .expect("clean teardown verifies");
    assert!(report.residual_ids.is_empty(), "{report:?}");
    assert!(
        report.reason.contains("sweep verifies servers"),
        "{}",
        report.reason
    );
}

#[test]
fn verify_teardown_reports_residual_campaign_resources() {
    let (_temporary, driver) = driver_with_scw(RESIDUAL_SWEEP_SCRIPT);
    let attempt = test_attempt();
    let run = fixture_run();
    let report = driver
        .verify_teardown("campaign", &attempt, &run)
        .expect("a residual sweep still reports");
    assert_eq!(report.residual_ids, vec![String::from("srv-1@fr-par-1")]);
    assert!(
        report.reason.contains("campaign-tagged resources remain"),
        "{}",
        report.reason
    );
}

#[test]
fn verify_teardown_surfaces_a_sweep_error() {
    let (_temporary, driver) = driver_with_scw(FAILING_SWEEP_SCRIPT);
    let attempt = test_attempt();
    let run = fixture_run();
    let error = driver
        .verify_teardown("campaign", &attempt, &run)
        .expect_err("a failed sweep cannot verify teardown");
    assert!(error.contains("exited with status"), "{error}");
}

#[test]
fn run_attempt_rejects_an_unknown_workload_before_allocating() {
    let driver = test_driver();
    let mut attempt = test_attempt();
    attempt.workload_id = String::from("compile-everything");
    let failure = driver
        .run_attempt("campaign", &attempt)
        .expect_err("an unknown workload cannot run");
    assert!(
        failure.reason.contains("unknown workload"),
        "{}",
        failure.reason
    );
    assert!(failure.resource_ids.is_empty(), "{failure:?}");
    assert!(!failure.allocation_uncertain);
}
