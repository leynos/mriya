//! Tests that an attached cache refuses a workspace at or inside its mount.
//!
//! Rsync runs with `--delete`, so a destination at or below the mounted cache
//! would remove cache entries absent from the local source. The guard depends
//! on the attached state, so these tests check both the refusal and the
//! unprotected path that must keep working.

use std::ffi::OsString;

use rstest::rstest;
use tempfile::TempDir;

use super::{super::*, fixtures::base_config};
use crate::test_support::ScriptedRunner;

/// Builds a temporary directory with a UTF-8 path.
fn utf8_temp_dir() -> (TempDir, Utf8PathBuf) {
    let dir = TempDir::new().expect("temp dir");
    let path = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).expect("utf8 path");
    (dir, path)
}

/// Builds rsync arguments for one transfer policy.
fn args_with(
    base_config: SyncConfig,
    mount: &str,
    destination: &str,
    protection: CacheProtection,
) -> Result<Vec<OsString>, SyncError> {
    let config = SyncConfig {
        remote_path: String::from(destination),
        volume_mount_path: String::from(mount),
        ssh_identity_file: None,
        ..base_config
    };
    let syncer =
        Syncer::new(config, ScriptedRunner::new()).expect("the test configuration should validate");
    let (_source_dir, source) = utf8_temp_dir();
    let remote_destination = SyncDestination::Remote {
        user: String::from("ubuntu"),
        host: String::from("1.2.3.4"),
        port: 2222,
        path: Utf8PathBuf::from(destination),
    };
    syncer.build_rsync_args_with_state(
        &source,
        &remote_destination,
        &protection.state(&mockable::DefaultEnv),
    )
}

/// A destination equal to, below, or spelled differently from the mount is
/// refused while a cache is attached.
#[rstest]
#[case::at_mount("/work/cache", "/work/cache")]
#[case::below_mount("/work/cache", "/work/cache/sub")]
#[case::trailing_separator("/work/cache", "/work/cache/")]
#[case::trailing_dot("/work/cache", "/work/cache/.")]
#[case::normalized_mount("/work/./cache", "/work/cache")]
#[case::normalized_destination("/work/cache", "/work/cache/./")]
fn an_attached_cache_refuses_a_destination_at_or_inside_the_mount(
    base_config: SyncConfig,
    #[case] mount: &str,
    #[case] destination: &str,
) {
    let err = args_with(base_config, mount, destination, CacheProtection::Attached)
        .expect_err("a destination at or inside the mounted cache must be refused");

    match err {
        SyncError::WorkspaceInsideCache {
            remote_path,
            mount_path,
        } => {
            assert_eq!(remote_path, destination, "the refused destination is named");
            assert_eq!(mount_path, mount, "the cache mount is named");
        }
        other => panic!("expected WorkspaceInsideCache, got {other:?}"),
    }
}

/// Without an attached cache the same destination transfers normally, so the
/// refusal depends on the attached state rather than the path alone.
#[rstest]
fn an_unprotected_transfer_allows_a_destination_inside_the_mount(base_config: SyncConfig) {
    let args = args_with(
        base_config,
        "/work/cache",
        "/work/cache",
        CacheProtection::Unprotected,
    )
    .expect("an unprotected transfer has no cache to protect");

    assert!(
        !args
            .windows(2)
            .any(|pair| pair.first() == Some(&OsString::from("--exclude"))
                && pair.get(1) == Some(&OsString::from("/cache"))),
        "an unprotected transfer must not add a cache exclusion: {args:?}"
    );
}

/// A source directory inside the mount is not the guard's concern; only the
/// remote destination can be the write target. This keeps the refusal from
/// firing on unrelated destinations and proves the builder reaches the end.
#[rstest]
fn an_attached_cache_allows_a_destination_outside_the_mount(base_config: SyncConfig) {
    let args = args_with(
        base_config,
        "/work/cache",
        "/work",
        CacheProtection::Attached,
    )
    .expect("a destination outside the mount should transfer");

    assert!(
        args.iter().any(|arg| arg == "-az"),
        "the builder should still produce a complete argv: {args:?}"
    );
}
