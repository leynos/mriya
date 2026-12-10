//! Complete-loader probes that read the process environment.
//!
//! The derived loader reads ambient environment variables, so each probe runs
//! in a child process with a controlled environment. The parent asserts that
//! the child succeeded; the child performs the configuration assertion.

use camino::Utf8PathBuf;
use mriya::ScalewayConfig;
use tempfile::TempDir;

/// Marker that turns the child process into the root-versus-section probe.
const ROOT_CHILD_MARKER: &str = "MRIYA_CONFIG_ROUNDTRIP_CHILD";
/// Marker that turns the child process into the YAML probe.
const YAML_CHILD_MARKER: &str = "MRIYA_CONFIG_ROUNDTRIP_YAML_CHILD";
/// TOML file name selected by the root-versus-section probe.
const CONFIG_FILE_NAME: &str = "mriya.toml";
/// YAML file name selected by the YAML probe.
const YAML_FILE_NAME: &str = "mriya.yaml";

/// Writes `contents` to `name` in `dir`.
fn write_fixture(dir: &TempDir, name: &str, contents: &str) -> std::io::Result<()> {
    let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf())
        .map_err(|path| std::io::Error::other(format!("non-UTF-8 path: {}", path.display())))?;
    let handle = cap_std::fs_utf8::Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
    handle.write(name, contents)
}

/// Builds a child test process with only the loader inputs set.
///
/// The child reads the process environment, so clearing it keeps an ambient
/// volume-ID override in either spelling from replacing the fixture value.
/// Only the fixture selector, its isolated discovery directories and the
/// required credentials are restored.
fn loader_child(
    exe: &std::path::Path,
    test_name: &str,
    config: &std::path::Path,
) -> std::process::Command {
    let home = config.parent().unwrap_or(config);
    let mut command = std::process::Command::new(exe);
    command
        .args(["--exact", test_name, "--nocapture"])
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home)
        .env("XDG_CONFIG_DIRS", home)
        .env("MRIYA_CONFIG_PATH", config)
        .env("SCW_SECRET_KEY", "dummy")
        .env(
            "SCW_DEFAULT_PROJECT_ID",
            "11111111-2222-3333-4444-555555555555",
        );
    command
}

/// Requires the child process to have succeeded.
fn assert_child_succeeds(output: &std::process::Output) {
    assert!(
        output.status.success(),
        "the loader child failed: {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Scenario: the complete loader reads a file with both volume locations.
///
/// Invariant: the root-level value the loader reads wins over the legacy
/// `[scaleway]` section an earlier release wrote.
#[test]
fn the_complete_loader_prefers_the_root_value_over_the_legacy_section() {
    if std::env::var_os(ROOT_CHILD_MARKER).is_some() {
        let loaded = ScalewayConfig::load_without_cli_args().expect("child config loads");
        assert_eq!(
            loaded.default_volume_id.as_deref(),
            Some("root-value"),
            "the root-level value must win over the legacy section"
        );
        return;
    }

    let dir = TempDir::new().expect("tempdir");
    write_fixture(
        &dir,
        CONFIG_FILE_NAME,
        concat!(
            "default_volume_id = \"root-value\"\n",
            "[scaleway]\n",
            "default_volume_id = \"section-value\"\n",
        ),
    )
    .expect("write config");
    let exe = std::env::current_exe().expect("current test binary");
    let output = loader_child(
        &exe,
        "the_complete_loader_prefers_the_root_value_over_the_legacy_section",
        &dir.path().join(CONFIG_FILE_NAME),
    )
    .env(ROOT_CHILD_MARKER, "1")
    .output()
    .expect("spawn the loader child");
    assert_child_succeeds(&output);
}

/// Scenario: the complete loader reads a root-level volume ID from YAML.
///
/// Invariant: the derived loader accepts YAML and reports the root-level
/// `default_volume_id`; the TOML-only store overlay contributes nothing for
/// that format.
#[test]
fn the_complete_loader_reads_a_yaml_volume_id() {
    if std::env::var_os(YAML_CHILD_MARKER).is_some() {
        let loaded = ScalewayConfig::load_without_cli_args().expect("child config loads");
        assert_eq!(
            loaded.default_volume_id.as_deref(),
            Some("file-value"),
            "the complete loader must read the YAML volume ID"
        );
        return;
    }

    let dir = TempDir::new().expect("tempdir");
    write_fixture(&dir, YAML_FILE_NAME, "default_volume_id: file-value\n").expect("write config");
    let exe = std::env::current_exe().expect("current test binary");
    let output = loader_child(
        &exe,
        "the_complete_loader_reads_a_yaml_volume_id",
        &dir.path().join(YAML_FILE_NAME),
    )
    .env(YAML_CHILD_MARKER, "1")
    .output()
    .expect("spawn the loader child");
    assert_child_succeeds(&output);
}
