//! Tests for the cache-release shell payload and status description.

use rstest::rstest;

use super::{
    super::{
        RemoteCommandOutput,
        SyncConfig,
        SyncError,
        Syncer,
        remote_command::{release_cache_command, remote_status_detail},
    },
    fixtures::{base_config, networking},
};
use crate::{backend::InstanceNetworking, test_support::ScriptedRunner};

#[rstest]
#[case("/mriya", "sync; if mountpoint -q /mriya; then sudo umount /mriya; fi")]
#[case(
    "/mnt/mriya cache",
    "sync; if mountpoint -q '/mnt/mriya cache'; then sudo umount '/mnt/mriya cache'; fi"
)]
fn release_cache_command_escapes_the_mount_path(#[case] mount_path: &str, #[case] expected: &str) {
    let command = release_cache_command(mount_path);
    assert_eq!(command, expected);
}

#[rstest]
#[case(Some(0), "", "remote command exited with status 0")]
#[case(Some(1), " boom\n", "remote command exited with status 1: boom")]
#[case(None, "", "remote command terminated without an exit status")]
#[case(
    None,
    " boom\n",
    "remote command terminated without an exit status: boom"
)]
fn remote_status_detail_describes_every_outcome(
    #[case] exit_code: Option<i32>,
    #[case] stderr: &str,
    #[case] expected: &str,
) {
    let output = RemoteCommandOutput {
        exit_code,
        stdout: String::new(),
        stderr: stderr.to_owned(),
    };
    assert_eq!(remote_status_detail(&output), expected);
}

#[rstest]
fn run_remote_without_a_completion_record_is_a_transport_failure(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let runner = ScriptedRunner::new();
    runner.push_missing_exit_code();
    let syncer = Syncer::new(base_config, runner).expect("the config should validate");
    let error = syncer
        .run_remote(&networking, "echo ok")
        .expect_err("a missing completion record cannot verify a status");

    assert!(
        matches!(error, SyncError::Transport { .. }),
        "expected a transport failure, got {error:?}"
    );
}
