//! Tests for per-arm remote command construction and cache routing.

use camino::Utf8Path;
use rstest::rstest;

use super::{
    super::{ArmCommand, SyncConfig, arm_targets_command, build_arm_command},
    fixtures::base_config,
};

/// Builds the arm command for `arm` with the given routing flag.
fn arm_command(config: &SyncConfig, arm: &str) -> String {
    let arm_dir = Utf8Path::new(&config.remote_path).join(arm);
    let target_dir = Utf8Path::new(&config.volume_mount_path)
        .join("target")
        .join(arm);
    build_arm_command(
        config,
        ArmCommand {
            arm_dir: &arm_dir,
            target_dir: &target_dir,
            environment: None,
            remote_command: "cargo test",
        },
    )
}

#[rstest]
fn arm_command_routes_the_shared_cache_and_a_distinct_target_directory(base_config: SyncConfig) {
    let baseline = arm_command(&base_config, "baseline");
    let candidate = arm_command(&base_config, "candidate");

    for command in [&baseline, &candidate] {
        assert!(
            command.contains("export CARGO_HOME=/mriya/cargo"),
            "the shared Cargo home stays under the mount: {command}"
        );
        assert!(command.contains("mountpoint -q /mriya"), "{command}");
    }
    assert!(
        baseline.contains("export CARGO_TARGET_DIR=/mriya/target/baseline"),
        "baseline arm target: {baseline}"
    );
    assert!(
        candidate.contains("export CARGO_TARGET_DIR=/mriya/target/candidate"),
        "candidate arm target: {candidate}"
    );
    assert!(
        baseline.contains("cd /remote/path/baseline && cargo test"),
        "{baseline}"
    );
    assert!(
        candidate.contains("cd /remote/path/candidate && cargo test"),
        "{candidate}"
    );
}

#[rstest]
fn arm_command_omits_cache_exports_when_routing_is_disabled(base_config: SyncConfig) {
    let config = SyncConfig {
        route_build_caches: false,
        ..base_config
    };

    let command = arm_command(&config, "baseline");

    assert!(!command.contains("CARGO_TARGET_DIR"), "{command}");
    assert!(!command.contains("CARGO_HOME"), "{command}");
    assert!(!command.contains("mountpoint -q"), "{command}");
    assert!(
        command.contains("cd /remote/path/baseline && cargo test"),
        "{command}"
    );
}

#[rstest]
#[case(
    "baseline",
    "export CARGO_TARGET_DIR='/mnt/mriya cache/target/baseline'"
)]
#[case(
    "candidate",
    "export CARGO_TARGET_DIR='/mnt/mriya cache/target/candidate'"
)]
fn arm_command_quotes_an_arm_target_with_spaces(
    base_config: SyncConfig,
    #[case] arm: &str,
    #[case] expected: &str,
) {
    let config = SyncConfig {
        volume_mount_path: String::from("/mnt/mriya cache"),
        ..base_config
    };

    let command = arm_command(&config, arm);

    assert!(command.contains(expected), "{command}");
    assert!(
        command.contains("mountpoint -q '/mnt/mriya cache'"),
        "{command}"
    );
}

#[rstest]
fn arm_targets_command_creates_one_target_directory_per_arm(base_config: SyncConfig) {
    let command =
        arm_targets_command(&base_config, &["baseline", "candidate"]).expect("routing is enabled");

    assert!(command.contains("mountpoint -q /mriya"), "{command}");
    assert!(
        command.contains("sudo mkdir -p /mriya/target/baseline /mriya/target/candidate"),
        "{command}"
    );
    assert!(
        command.contains("sudo chown ubuntu /mriya/target/baseline /mriya/target/candidate"),
        "{command}"
    );
}

#[rstest]
fn arm_targets_command_is_absent_when_routing_is_disabled(base_config: SyncConfig) {
    let config = SyncConfig {
        route_build_caches: false,
        ..base_config
    };

    assert_eq!(
        arm_targets_command(&config, &["baseline", "candidate"]),
        None
    );
}
