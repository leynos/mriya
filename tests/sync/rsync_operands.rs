//! Regression tests proving every public sync entry point terminates rsync
//! option parsing before an option-shaped source path.

use std::net::{IpAddr, Ipv4Addr};

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs_utf8::Dir};
use mriya::{
    InstanceNetworking,
    sync::{SyncConfig, SyncDestination, SyncError, Syncer},
};
use tempfile::TempDir;

use super::{
    test_doubles::ScriptedRunner,
    test_helpers::{base_sync_config, temp_dir, utf8_path},
};
use crate::operand_source::{
    MARKER_CONTENT,
    MARKER_FILE,
    assert_operands_follow_terminator,
    assert_remote_operands_follow_terminator,
    option_shaped_source,
};

/// The base configuration with no identity file, keeping the generated remote
/// shell independent of the caller's `HOME`.
fn config_without_identity() -> SyncConfig {
    SyncConfig {
        ssh_identity_file: None,
        ..base_sync_config()
    }
}

/// A fresh local destination directory and its UTF-8 path.
fn local_destination() -> Result<(TempDir, Utf8PathBuf), SyncError> {
    let dir = temp_dir("rsync operand destination")?;
    let path = utf8_path(dir.path().to_path_buf(), "rsync operand destination path")?;
    Ok((dir, path))
}

/// Loopback networking, matching the scripted backend's readiness result.
fn networking() -> InstanceNetworking {
    InstanceNetworking {
        public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        ssh_port: 22,
    }
}

/// Reads a file through the filesystem root, matching the other test helpers.
fn read_file(path: &Utf8Path) -> Result<String, std::io::Error> {
    let fs = Dir::open_ambient_dir("/", ambient_authority())?;
    fs.read_to_string(path.strip_prefix("/").unwrap_or(path))
}

/// `Syncer::sync` must place the cwd-relative option-shaped source after `--`.
#[test]
fn sync_places_an_option_shaped_source_after_the_terminator() {
    let source = option_shaped_source().expect("the option-shaped fixture should build");
    let (_destination_dir, destination_path) =
        local_destination().expect("the destination should build");
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer =
        Syncer::new(config_without_identity(), runner.clone()).expect("config should validate");

    syncer
        .sync(
            source.name(),
            &SyncDestination::Local {
                path: destination_path.clone(),
            },
        )
        .expect("the scripted sync should succeed");

    let invocations = runner.invocations();
    assert_eq!(
        invocations.len(),
        1,
        "sync makes one rsync call: {invocations:?}"
    );
    let rsync = invocations
        .first()
        .expect("the rsync invocation was recorded");
    assert_eq!(rsync.program, "rsync", "the invocation must be rsync");
    assert_operands_follow_terminator(&rsync.args, source.name(), destination_path.as_str());
}

/// `Syncer::sync_and_run` must use the same operand layout and then run the
/// workload over SSH, returning its exit code.
#[test]
fn sync_and_run_places_an_option_shaped_source_after_the_terminator() {
    let source = option_shaped_source().expect("the option-shaped fixture should build");
    let runner = ScriptedRunner::new();
    runner.push_success();
    runner.push_exit_code(7);
    let syncer =
        Syncer::new(config_without_identity(), runner.clone()).expect("config should validate");

    let output = syncer
        .sync_and_run(source.name(), &networking(), "echo ok")
        .expect("the scripted sync and workload should run");

    assert_eq!(
        output.exit_code,
        Some(7),
        "the SSH workload exit code must be returned"
    );
    let invocations = runner.invocations();
    assert_eq!(invocations.len(), 2, "sync then workload: {invocations:?}");
    let rsync = invocations
        .first()
        .expect("the rsync invocation was recorded");
    let ssh = invocations.get(1).expect("the ssh invocation was recorded");
    assert_eq!(rsync.program, "rsync", "the first call must be rsync");
    assert_eq!(ssh.program, "ssh", "the second call must be ssh");
    assert_remote_operands_follow_terminator(
        &rsync.args,
        source.name(),
        "ubuntu@127.0.0.1:/remote",
    );
}

/// Real rsync must copy the marker out of an option-shaped directory.
///
/// Exit status alone is not enough: without the terminator rsync can read
/// `-e.../` as the `--rsh` option, list nothing and still exit zero, so the
/// assertion is on the transferred contents.
#[test]
fn real_rsync_transfers_an_option_shaped_source_literally() {
    let source = option_shaped_source().expect("the option-shaped fixture should build");
    let (_destination_dir, destination_path) =
        local_destination().expect("the destination should build");
    let syncer =
        Syncer::with_process_runner(config_without_identity()).expect("config should validate");

    syncer
        .sync(
            source.name(),
            &SyncDestination::Local {
                path: destination_path.clone(),
            },
        )
        .expect("real rsync should succeed");

    let copied = read_file(&destination_path.join(MARKER_FILE))
        .expect("the transferred marker should be readable");
    assert_eq!(
        copied, MARKER_CONTENT,
        "the marker must arrive with the source contents"
    );
}
