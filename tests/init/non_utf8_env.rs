//! Regression tests for the `[init]` environment scan.
//!
//! The overlay decides whether an environment value replaces a file value.
//! Enumerating the process environment must never abort the command because an
//! unrelated value is not valid Unicode; these cases prove that in child
//! processes, since the test runner's own environment must not be mutated.

/// Runs `mriya init` with a config file whose `[init] volume_size_gb` is out
/// of range.
///
/// The child inherits none of the test process's environment. It carries valid
/// dummy credentials, so `ScalewayConfig` loads and the `[init]` overlay runs,
/// plus an unrelated non-UTF-8 value. The overlay rejects the size after
/// scanning the environment, which proves the scan completed rather than
/// panicking on the unrelated value.
#[cfg(unix)]
#[test]
fn a_non_utf8_environment_value_does_not_abort_the_init_overlay() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt as _};

    use camino::Utf8PathBuf;
    use cap_std::{ambient_authority, fs::PermissionsExt as _, fs_utf8::Dir};

    let dir = tempfile::TempDir::new().expect("a temporary fixture directory");
    let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf())
        .expect("the fixture path should be UTF-8");
    let handle = Dir::open_ambient_dir(&root, ambient_authority())
        .expect("the fixture directory should open");
    // One greater than `u32::MAX`, so the value stays out of range if the
    // field is widened to `u64` later.
    let out_of_range = u64::from(u32::MAX) + 1;
    handle
        .write(
            "mriya.toml",
            format!("[init]\nvolume_size_gb = {out_of_range}\n"),
        )
        .expect("the fixture should write");
    handle
        .set_permissions("mriya.toml", cap_std::fs::Permissions::from_mode(0o600))
        .expect("the fixture should be owner-only");

    let mut command = crate::test_binary::mriya_cmd().expect("the CLI binary should build");
    command
        .env_clear()
        .env("MRIYA_CONFIG_PATH", root.join("mriya.toml"))
        .env("HOME", &root)
        .env("XDG_CONFIG_HOME", &root)
        .env("XDG_CONFIG_DIRS", &root)
        .env("SCW_SECRET_KEY", "dummy")
        .env(
            "SCW_DEFAULT_PROJECT_ID",
            "11111111-2222-3333-4444-555555555555",
        )
        .env(
            "MRIYA_UNRELATED_NON_UTF8",
            OsString::from_vec(vec![0xff, 0xfe]),
        )
        .arg("init");
    let output = command.output().expect("the child should run");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        !stderr.contains("panicked at"),
        "the overlay must not panic on an unrelated non-UTF-8 value: {stderr}"
    );
    assert_ne!(
        output.status.code(),
        Some(101),
        "a panic exit must not be the outcome: {stderr}"
    );
    assert!(
        stderr.contains("out of range for a decimal gigabyte count"),
        "the overlay must reject the oversized value after scanning the environment: {stderr}"
    );
}

/// A child process that loads the init configuration directly with an
/// unrelated non-UTF-8 environment variable.
#[cfg(unix)]
#[test]
fn the_library_loader_tolerates_an_unrelated_non_utf8_value() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt as _};

    const CHILD_MARKER: &str = "MRIYA_INIT_NON_UTF8_CHILD";
    if std::env::var_os(CHILD_MARKER).is_some() {
        let loaded = mriya::load_init_config_without_cli_args()
            .expect("the loader should survive an unrelated non-UTF-8 value");
        assert_eq!(
            loaded.volume_size_gb, 42,
            "the [init] section should still be read after scanning the environment"
        );
        return;
    }

    let dir = tempfile::TempDir::new().expect("a temporary fixture directory");
    let root = camino::Utf8PathBuf::from_path_buf(dir.path().to_path_buf())
        .expect("the fixture path should be UTF-8");
    let handle = cap_std::fs_utf8::Dir::open_ambient_dir(&root, cap_std::ambient_authority())
        .expect("the fixture directory should open");
    handle
        .write("mriya.toml", "[init]\nvolume_size_gb = 42\n")
        .expect("the fixture should write");
    let exe = std::env::current_exe().expect("the test binary should resolve");
    let output = std::process::Command::new(exe)
        .args([
            "--exact",
            "init::non_utf8_env::the_library_loader_tolerates_an_unrelated_non_utf8_value",
            "--nocapture",
        ])
        .env_clear()
        .env("MRIYA_CONFIG_PATH", root.join("mriya.toml"))
        .env("HOME", &root)
        .env("XDG_CONFIG_HOME", &root)
        .env("XDG_CONFIG_DIRS", &root)
        .env("SCW_SECRET_KEY", "dummy")
        .env(
            "SCW_DEFAULT_PROJECT_ID",
            "11111111-2222-3333-4444-555555555555",
        )
        .env(
            "MRIYA_UNRELATED_NON_UTF8",
            OsString::from_vec(vec![0xff, 0xfe]),
        )
        .env(CHILD_MARKER, "1")
        .output()
        .expect("the child should run");
    assert!(
        output.status.success(),
        "the library loader child failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
