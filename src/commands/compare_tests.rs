//! Staging facts and partial manifests for a comparison.

use camino::Utf8PathBuf;
use mriya::{
    RunManifest,
    provenance::{ManifestMode, RequestRecord},
    sync::{SyncConfig, Syncer},
    test_support::ScriptedRunner,
};

use super::stage_compare_arms;
use crate::cli_args::{CompareArmSource, CompareArmSpec};

/// Builds a syncer over a scripted runner.
fn syncer(runner: ScriptedRunner) -> Syncer<ScriptedRunner> {
    let config = SyncConfig {
        rsync_bin: String::from("rsync"),
        ssh_bin: String::from("ssh"),
        ssh_user: String::from("ubuntu"),
        remote_path: String::from("/remote/path"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: false,
        create_cache_directories: false,
    };
    Syncer::new(config, runner).expect("the syncer should build")
}

fn manifest() -> RunManifest {
    let request = RequestRecord {
        image_label: String::from("ubuntu"),
        instance_type: String::from("DEV1-S"),
        zone: String::from("fr-par-1"),
        architecture: String::from("x86_64"),
        cache_volume_id: None,
        boot_volume_type: None,
        boot_volume_size_gb: None,
        cloud_init_requested: false,
        run_id: Some(String::from("run-1")),
        expires_at_unix_seconds: None,
    };
    RunManifest::new_at(
        "run-1",
        ManifestMode::Compare,
        request,
        String::from("2026-01-01T00:00:00Z"),
    )
}

/// Queues the nine runner calls one working-tree stage makes.
fn queue_stage(runner: &ScriptedRunner) {
    for _ in 0..9 {
        runner.push_success();
    }
}

fn source(name: &str, path: &camino::Utf8Path) -> CompareArmSpec {
    CompareArmSpec {
        name: String::from(name),
        source: CompareArmSource::WorkingTree(path.to_path_buf()),
    }
}

#[test]
fn every_staged_arm_is_recorded_with_its_name() {
    let first_dir = tempfile::TempDir::new().expect("the first tree");
    let second_dir = tempfile::TempDir::new().expect("the second tree");
    let first = Utf8PathBuf::from_path_buf(first_dir.path().to_path_buf()).expect("UTF-8");
    let second = Utf8PathBuf::from_path_buf(second_dir.path().to_path_buf()).expect("UTF-8");
    let runner = ScriptedRunner::new();
    queue_stage(&runner);
    queue_stage(&runner);
    let syncer = syncer(runner);
    let mut manifest = manifest();
    let arms = [source("baseline", &first), source("candidate", &second)];

    let staged = stage_compare_arms(&arms, &syncer, camino::Utf8Path::new("."), &mut manifest)
        .expect("both arms should stage");

    assert_eq!(staged.len(), 2);
    assert_eq!(manifest.sources.len(), 2);
    let names = manifest
        .sources
        .iter()
        .filter_map(|source| source.arm.as_deref())
        .collect::<Vec<_>>();
    assert_eq!(names, vec!["baseline", "candidate"]);
}

#[test]
fn a_failed_second_arm_keeps_the_first_arm_facts() {
    let first_dir = tempfile::TempDir::new().expect("the first tree");
    let first = Utf8PathBuf::from_path_buf(first_dir.path().to_path_buf()).expect("UTF-8");
    let runner = ScriptedRunner::new();
    queue_stage(&runner);
    let syncer = syncer(runner);
    let mut manifest = manifest();
    let arms = [
        source("baseline", &first),
        source("candidate", camino::Utf8Path::new("/missing/candidate")),
    ];

    let err = stage_compare_arms(&arms, &syncer, camino::Utf8Path::new("."), &mut manifest)
        .expect_err("a missing source must fail staging");

    assert!(err.to_string().contains("candidate") || err.to_string().contains("missing"));
    assert_eq!(manifest.sources.len(), 1);
    assert_eq!(
        manifest.sources.first().and_then(|s| s.arm.as_deref()),
        Some("baseline")
    );
}
