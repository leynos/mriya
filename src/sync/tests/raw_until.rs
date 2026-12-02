//! The deadline-bounded raw SSH entry point really bounds its call.
//!
//! `Syncer::run_remote_raw_until` is public API, so it needs a behavioural
//! check that its deadline reaches the runner. The stub SSH executable sleeps
//! far past the deadline; without the bound the test would wait thirty seconds
//! and fail on its own elapsed-time assertion.

use std::time::{Duration, Instant};

use cap_std::{
    ambient_authority,
    fs::{Dir, Permissions, PermissionsExt},
};
use rstest::rstest;
use tempfile::TempDir;

use super::{
    super::{StreamingCommandRunner, SyncError, Syncer},
    fixtures::{base_config, networking},
};
use crate::{backend::InstanceNetworking, sync::SyncConfig};

/// A call that outlives its deadline is stopped and reported as such.
#[rstest]
fn run_remote_raw_until_stops_an_ssh_call_at_its_deadline(
    base_config: SyncConfig,
    networking: InstanceNetworking,
) {
    let sandbox = TempDir::new().expect("the sandbox should be created");
    let dir = Dir::open_ambient_dir(sandbox.path(), ambient_authority())
        .expect("the sandbox should open");
    dir.write("ssh", "#!/bin/sh\nsleep 30\n")
        .expect("the stub should be written");
    dir.set_permissions("ssh", Permissions::from_mode(0o755))
        .expect("the stub should be executable");
    let config = SyncConfig {
        ssh_bin: sandbox.path().join("ssh").to_string_lossy().into_owned(),
        ..base_config
    };
    let syncer = Syncer::new(config, StreamingCommandRunner).expect("config should validate");
    let started = Instant::now();

    let err = syncer
        .run_remote_raw_until(&networking, "true", started + Duration::from_millis(150))
        .expect_err("the stub ssh outlives its deadline");

    assert!(
        matches!(err, SyncError::DeadlineExceeded { .. }),
        "expected a deadline error, got {err:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the call must return near its deadline, took {:?}",
        started.elapsed()
    );
}
