//! Tests for the cache-release shell payload and status description.

use rstest::rstest;

use super::super::{
    RemoteCommandOutput,
    WrapperOutcome,
    remote_command::{release_cache_command, remote_status_detail},
};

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
        wrapper: WrapperOutcome::WorkloadFinished,
    };
    assert_eq!(remote_status_detail(&output), expected);
}
