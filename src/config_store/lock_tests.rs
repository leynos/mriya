//! Tests for the cross-process volume-configuration lock.
//!
//! The lock is an OS advisory lock, so these tests exercise real handles
//! rather than a mock: a second acquisition must block until the first guard
//! drops, and the lock file must stay private.

use std::{
    sync::{
        Arc,
        Barrier,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use camino::Utf8Path;
use rstest::{fixture, rstest};
use tempfile::TempDir;

use super::VolumeConfigLock;
use crate::config_store::ConfigStoreError;

/// A temporary directory and the configuration path whose lock lives in it.
#[fixture]
fn config_dir() -> (TempDir, camino::Utf8PathBuf) {
    let temp = TempDir::new().expect("a temporary directory must be created");
    let path = camino::Utf8PathBuf::from_path_buf(temp.path().join("mriya.toml"))
        .expect("the temporary path must be UTF-8");
    (temp, path)
}

/// Returns the lock-file path for `config`.
fn lock_path(config: &Utf8Path) -> camino::Utf8PathBuf {
    config
        .parent()
        .expect("the configuration path has a parent")
        .join(format!(
            ".{name}.lock",
            name = config
                .file_name()
                .expect("the configuration path has a file name")
        ))
}

/// A second acquisition on the same path cannot complete while the first
/// guard is held, and succeeds once it drops.
///
/// Runs on every supported target, so the Windows lock is held to the same
/// exclusion contract as the Unix one.
#[rstest]
fn a_held_lock_excludes_a_second_acquisition(config_dir: (TempDir, camino::Utf8PathBuf)) {
    let (_temp, config) = config_dir;
    let guard = VolumeConfigLock::acquire(&config).expect("the first lock must be acquired");
    let acquired = Arc::new(AtomicBool::new(false));
    let barrier = Arc::new(Barrier::new(2));

    let worker = {
        let target = config.clone();
        let observed = Arc::clone(&acquired);
        let gate = Arc::clone(&barrier);
        thread::spawn(move || {
            gate.wait();
            let second = VolumeConfigLock::acquire(&target);
            observed.store(second.is_ok(), Ordering::SeqCst);
        })
    };

    barrier.wait();
    // Give the second acquisition ample time to reach the blocking call; it
    // must still not have completed.
    thread::sleep(Duration::from_millis(200));
    assert!(
        !acquired.load(Ordering::SeqCst),
        "the second acquisition must block while the guard is held"
    );

    drop(guard);
    worker.join().expect("the waiting acquirer must finish");
    assert!(
        acquired.load(Ordering::SeqCst),
        "the second acquisition must succeed once the guard drops"
    );
}

/// On Unix the lock file is created with mode `0o600`, so neither the
/// configuration nor the lock that gates it is world-readable.
#[cfg(unix)]
#[rstest]
fn the_lock_file_is_created_with_owner_only_mode(
    config_dir: (TempDir, camino::Utf8PathBuf),
) -> Result<(), String> {
    use cap_std::fs::PermissionsExt as _;

    let (_temp, config) = config_dir;
    let guard = VolumeConfigLock::acquire(&config).map_err(|error| error.to_string())?;
    let lock = lock_path(&config);
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(
        lock.parent().expect("the lock has a parent"),
        cap_std::ambient_authority(),
    )
    .map_err(|error| format!("the lock directory must open: {error}"))?;
    let metadata = dir
        .metadata(lock.file_name().expect("the lock has a file name"))
        .map_err(|error| format!("the lock metadata must load: {error}"))?;

    drop(guard);
    let mode = metadata.permissions().mode() & 0o777;
    if mode != 0o600 {
        return Err(format!("the lock mode must be 0o600, found {mode:o}"));
    }
    Ok(())
}

/// The lock file survives its guard, because removing it would let a third
/// process lock a different inode.
#[rstest]
fn the_lock_file_survives_the_guard(
    config_dir: (TempDir, camino::Utf8PathBuf),
) -> Result<(), String> {
    let (_temp, config) = config_dir;
    drop(VolumeConfigLock::acquire(&config).map_err(|error| error.to_string())?);

    if !lock_path(&config).exists() {
        return Err(String::from(
            "the stable lock file must remain after the guard drops",
        ));
    }
    Ok(())
}

/// A configuration path without a file name is refused rather than locking a
/// directory.
#[rstest]
fn a_nameless_configuration_path_is_refused() {
    let error = VolumeConfigLock::acquire(Utf8Path::new("/"))
        .expect_err("a nameless configuration path must be refused");

    assert!(
        matches!(error, ConfigStoreError::InvalidStructure { .. }),
        "a nameless path must be an invalid structure: {error:?}"
    );
}

/// A lock error names the file it could not lock, so the operator can find it.
#[rstest]
fn an_io_failure_names_the_lock_path() {
    // Opening a directory as the lock file fails on every supported target.
    let temp = TempDir::new().expect("a temporary directory must be created");
    let config = camino::Utf8PathBuf::from_path_buf(temp.path().join("mriya.toml"))
        .expect("the temporary path must be UTF-8");
    let lock = lock_path(&config);
    let root = Utf8Path::from_path(temp.path()).expect("the temporary path must be UTF-8");
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(root, cap_std::ambient_authority())
        .expect("the temporary directory must open");
    dir.create_dir(lock.file_name().expect("the lock has a file name"))
        .expect("the blocking directory must be created");

    let error = VolumeConfigLock::acquire(&config)
        .expect_err("a directory in place of the lock file must fail");

    let ConfigStoreError::Io { path, .. } = error else {
        panic!("a failed open must be an I/O error");
    };
    assert_eq!(path, lock);
}

/// `write_volume_id` takes the same lock a cleanup guard holds, so a
/// configuration write waits while cleanup is between its check and its
/// change.
///
/// The writer is spawned on the same store the cleanup guard is held against.
/// A writer that took a *different* lock file, or none at all, would finish
/// while the guard is held; the assertion measures the block, so removing the
/// guard from `write_volume_id` fails this test.
#[rstest]
fn a_volume_write_waits_for_the_cleanup_guard(
    config_dir: (TempDir, camino::Utf8PathBuf),
) -> std::result::Result<(), String> {
    use std::sync::mpsc;

    use crate::config_store::{ConfigWriter as _, test_support::store_selecting};

    let (temp, _config) = config_dir;
    let root = camino::Utf8Path::from_path(temp.path())
        .ok_or_else(|| String::from("the temporary path must be UTF-8"))?;
    // The selected file must exist: discovery refuses a selector that names a
    // file it cannot find, which is how production fails on a stale override.
    cap_std::fs_utf8::Dir::open_ambient_dir(root, cap_std::ambient_authority())
        .map_err(|error| format!("the fixture directory must open: {error}"))?
        .write("mriya.toml", "# fixture configuration\n")
        .map_err(|error| format!("the fixture configuration must be written: {error}"))?;
    let store = store_selecting(root, "mriya.toml");
    let guard = store
        .lock_volume_config()
        .map_err(|error| error.to_string())?;

    let (finished, finished_rx) = mpsc::channel();
    let writer = {
        let writer_store = store.clone();
        thread::spawn(move || {
            let result = writer_store.write_volume_id("vol-cache", true);
            let _receiver = finished.send(result.is_ok());
        })
    };

    // A writer that shares the lock cannot finish inside this window; one
    // that does not share it finishes almost immediately.
    thread::sleep(Duration::from_millis(300));
    if finished_rx.try_recv().is_ok() {
        return Err(String::from(
            "write_volume_id must wait while the cleanup guard is held",
        ));
    }
    drop(guard);
    let wrote = finished_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|error| format!("the writer must finish once the guard drops: {error}"))?;
    writer
        .join()
        .map_err(|_| String::from("the writer thread must not panic"))?;
    if !wrote {
        return Err(String::from("the released write must succeed"));
    }
    // The written ID is what the release path produced, proving the writer ran
    // to completion against the locked file rather than failing early.
    let current = store
        .current_volume_id()
        .map_err(|error| error.to_string())?;
    if current.as_deref() != Some("vol-cache") {
        return Err(format!("the write must record the volume: {current:?}"));
    }
    Ok(())
}

/// A held guard keeps the Windows lock file locked against another handle.
///
/// The probe uses a non-blocking standard lock, so it fails if
/// `lock_exclusively` dropped the converted handle and released the lock
/// immediately.
#[cfg(windows)]
#[rstest]
fn a_held_windows_lock_rejects_another_handle(
    config_dir: (TempDir, camino::Utf8PathBuf),
) -> Result<(), String> {
    let (_temp, config) = config_dir;
    let guard = VolumeConfigLock::acquire(&config).map_err(|error| error.to_string())?;
    let lock = lock_path(&config);
    let parent = lock
        .parent()
        .ok_or_else(|| String::from("the lock path has a parent"))?;
    let name = lock
        .file_name()
        .ok_or_else(|| String::from("the lock path has a name"))?;
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(parent, cap_std::ambient_authority())
        .map_err(|error| format!("the lock directory must open: {error}"))?;
    let mut options = cap_std::fs_utf8::OpenOptions::new();
    options.read(true).write(true);
    let file = dir
        .open_with(name, &options)
        .map_err(|error| format!("the lock file must open: {error}"))?
        .into_std();

    match file.try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => {}
        Ok(()) => return Err(String::from("the held lock must reject another handle")),
        Err(std::fs::TryLockError::Error(error)) => {
            return Err(format!("the lock probe failed: {error}"));
        }
    }
    drop(guard);
    Ok(())
}
