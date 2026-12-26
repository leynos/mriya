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

/// A wildcard spelling of the remote destination is refused while a cache is
/// attached, because rsync could let the remote shell expand it.
#[rstest]
#[case("/work/build*")]
#[case("/work/build?")]
#[case("/work/build[1]")]
#[case("/work/build]")]
fn an_attached_cache_refuses_a_wildcard_destination(
    base_config: SyncConfig,
    #[case] destination: &str,
) {
    let err = args_with(
        base_config,
        "/mriya",
        destination,
        CacheProtection::Attached,
    )
    .expect_err("a wildcard destination must be refused while a cache is attached");

    match err {
        SyncError::RemotePathWildcard { remote_path } => {
            assert_eq!(remote_path, destination);
        }
        other => panic!("expected RemotePathWildcard, got {other:?}"),
    }
}

/// Without an attached cache, a wildcard destination still transfers as before.
#[rstest]
fn an_unprotected_transfer_allows_a_wildcard_destination(base_config: SyncConfig) {
    let args = args_with(
        base_config,
        "/mriya",
        "/work/build[1]",
        CacheProtection::Unprotected,
    )
    .expect("an unprotected transfer keeps its existing path behaviour");

    assert!(
        args.iter().any(|arg| arg == "-az"),
        "the builder should still produce a complete argv: {args:?}"
    );
}

/// Alias refusal reported by the guest for one direct transfer.
#[derive(Clone, Copy, Debug)]
enum AliasCase {
    /// The destination path resolves through an alias.
    Workspace,
    /// The cache mount path resolves through an alias.
    Mount,
}

impl AliasCase {
    /// Returns the guest status line that reports this alias.
    const fn status_stdout(self) -> &'static str {
        match self {
            Self::Workspace => "MRIYA_CACHE_STATUS=workspace-aliased\n",
            Self::Mount => "MRIYA_CACHE_STATUS=mount-aliased\n",
        }
    }

    /// Returns the guest diagnostic that accompanies the status line.
    const fn detail(self) -> &'static str {
        match self {
            Self::Workspace => "mriya: workspace /actual/work resolves to /srv/real\n",
            Self::Mount => "mriya: cache mount path /mriya resolves to /srv/mount\n",
        }
    }

    /// Returns the typed error expected from the transfer.
    fn expected(self) -> SyncError {
        match self {
            Self::Workspace => SyncError::WorkspaceAliased {
                remote_path: String::from("/actual/work"),
            },
            Self::Mount => SyncError::MountAliased {
                mount_path: String::from("/mriya"),
            },
        }
    }
}

/// Runs a direct attached-cache transfer with a remote destination that may
/// differ from the configured workspace path.
fn direct_attached_sync(
    base_config: SyncConfig,
    mount: &str,
    destination_path: &str,
    runner: crate::test_support::ScriptedRunner,
) -> (Result<(), SyncError>, crate::test_support::ScriptedRunner) {
    let config = SyncConfig {
        remote_path: String::from("/configured"),
        volume_mount_path: String::from(mount),
        ssh_identity_file: None,
        ..base_config
    };
    let syncer = Syncer::new(config, runner.clone()).expect("the configuration should validate");
    let (_source_dir, source) = utf8_temp_dir();
    let destination = SyncDestination::Remote {
        user: String::from("ubuntu"),
        host: String::from("1.2.3.4"),
        port: 2222,
        path: Utf8PathBuf::from(destination_path),
    };
    let result = syncer.sync_with_env(
        &source,
        &destination,
        &TransferPolicy::new(&mockable::DefaultEnv, CacheProtection::Attached),
    );
    (result, runner)
}

/// A direct `sync_with_env` call checks the actual destination supplied to it,
/// not only the configured remote workspace, before rsync can run.
#[rstest]
fn direct_attached_sync_checks_the_actual_destination(base_config: SyncConfig) {
    let runner = ScriptedRunner::new();
    runner.push_success();
    runner.push_success();
    let (result, recorded) = direct_attached_sync(base_config, "/mriya", "/actual/work", runner);
    assert!(result.is_ok(), "a clear guest should transfer: {result:?}");

    let invocations = recorded.invocations();
    assert_eq!(
        invocations.len(),
        2,
        "alias check then rsync: {invocations:?}"
    );
    let guard = invocations.first().expect("the alias check invocation");
    assert_eq!(guard.program, "ssh", "the alias check runs over SSH");
    let command = guard.command_string();
    assert!(
        command.contains("/actual/work") && command.contains("/mriya"),
        "the guard must check the actual destination and the mount: {command}"
    );
    assert!(
        !command.contains("/configured"),
        "the configured workspace must not replace the actual destination: {command}"
    );
    assert_eq!(
        invocations.get(1).map(|call| call.program.as_str()),
        Some("rsync"),
        "rsync runs only after the alias check succeeds"
    );
}

/// An aliased destination or cache mount reported by the guest is refused
/// before rsync.
#[rstest]
#[case::workspace(AliasCase::Workspace)]
#[case::mount(AliasCase::Mount)]
fn direct_attached_sync_refuses_an_aliased_path(base_config: SyncConfig, #[case] alias: AliasCase) {
    let runner = ScriptedRunner::new();
    runner.push_output(Some(125), alias.status_stdout(), alias.detail());
    let (result, recorded) = direct_attached_sync(base_config, "/mriya", "/actual/work", runner);
    let err = result.expect_err("an aliased path must be refused");
    assert_eq!(
        err,
        alias.expected(),
        "the refusal must name the aliased path"
    );
    assert_eq!(
        recorded.invocations().len(),
        1,
        "rsync must not run after an alias refusal"
    );
}

/// A failed alias-check SSH call is reported as a command failure rather than
/// silently allowing the transfer.
#[rstest]
fn direct_attached_sync_reports_a_failed_alias_check(base_config: SyncConfig) {
    let runner = ScriptedRunner::new();
    runner.push_output(Some(255), "", "Connection reset by peer\n");
    let (result, recorded) = direct_attached_sync(base_config, "/mriya", "/actual/work", runner);
    let err = result.expect_err("a failed alias check must stop the transfer");
    assert!(
        matches!(
            err,
            SyncError::CommandFailure {
                status: Some(255),
                ..
            }
        ),
        "unexpected error: {err:?}"
    );
    assert_eq!(
        recorded.invocations().len(),
        1,
        "rsync must not run when the alias check cannot complete"
    );
}

/// The shared guard exits with the requested status when it finds an alias and
/// exits zero when equivalent spellings resolve to their normalized paths.
#[cfg(unix)]
#[rstest]
fn sync_alias_guard_uses_the_requested_exit_status() {
    use std::process::Command;

    let guard = crate::sync::guest_alias_guard_script("/work/alias", "/mriya", 125);
    let script = format!(
        concat!(
            "readlink() {{\n",
            "  for mriya_arg in \"$@\"; do mriya_target=$mriya_arg; done\n",
            "  if [ \"$mriya_target\" = \"/work/alias\" ]; then\n",
            "    printf '%s\\n' \"/srv/real\"\n",
            "  else\n",
            "    printf '%s\\n' \"/mriya\"\n",
            "  fi\n",
            "}}\n",
            "{guard}"
        ),
        guard = guard,
    );
    let output = Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .output()
        .expect("the shell should start");
    assert_eq!(
        output.status.code(),
        Some(125),
        "an alias must exit with the requested status: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("MRIYA_CACHE_STATUS=workspace-aliased"),
        "the guard must print the workspace alias status"
    );
}
