//! Complete-loader probes that read the process environment.
//!
//! The derived loader reads ambient environment variables, so each probe runs
//! in a child process with a controlled environment. The parent asserts that
//! the child succeeded; the child performs the configuration assertion.

use camino::Utf8PathBuf;
use mriya::{InitConfig, ScalewayConfig, load_init_config_without_cli_args};
use tempfile::TempDir;

/// Marker that turns the child process into the root-versus-section probe.
const ROOT_CHILD_MARKER: &str = "MRIYA_CONFIG_ROUNDTRIP_CHILD";
/// Marker that turns the child process into the YAML probe.
const YAML_CHILD_MARKER: &str = "MRIYA_CONFIG_ROUNDTRIP_YAML_CHILD";
/// Marker that turns the child process into the lowercase environment probe.
const LOWERCASE_ENV_CHILD_MARKER: &str = "MRIYA_CONFIG_ROUNDTRIP_LOWERCASE_ENV_CHILD";
/// Marker that turns the child process into the blank environment probe.
const BLANK_ENV_CHILD_MARKER: &str = "MRIYA_CONFIG_ROUNDTRIP_BLANK_ENV_CHILD";
/// Marker that turns the child process into the symlink probe.
const SYMLINK_CHILD_MARKER: &str = "MRIYA_CONFIG_ROUNDTRIP_SYMLINK_CHILD";
/// Marker that turns the child process into the init section probe.
const INIT_SECTION_CHILD_MARKER: &str = "MRIYA_CONFIG_ROUNDTRIP_INIT_SECTION_CHILD";
/// Marker that turns the child process into the effective root-error probe.
const INIT_ROOT_ERROR_CHILD_MARKER: &str = "MRIYA_CONFIG_ROUNDTRIP_INIT_ROOT_ERROR_CHILD";
/// TOML file name selected by the root-versus-section probe.
const CONFIG_FILE_NAME: &str = "mriya.toml";
/// YAML file name selected by the YAML probe.
const YAML_FILE_NAME: &str = "mriya.yaml";

/// Metadata shared by the root-versus-section and lowercase-env probes.
#[derive(Clone, Copy)]
struct VolumeIdCase {
    /// Exact test name passed to the child binary.
    test_name: &'static str,
    /// Environment marker that selects the child branch.
    marker: &'static str,
    /// TOML document written to the fixture.
    contents: &'static str,
    /// Extra environment variables supplied to the child.
    extra_env: &'static [(&'static str, &'static str)],
    /// Volume ID the child must resolve.
    expected: &'static str,
}

/// One child-process probe definition.
struct Probe<'a> {
    /// Exact test name passed to the child binary.
    test_name: &'a str,
    /// Environment marker that selects the child branch.
    marker: &'a str,
    /// Extra environment variables supplied to the child.
    extra_env: &'a [(&'a str, &'a str)],
}

impl Probe<'_> {
    /// Runs the child branch or spawns this test binary with an isolated
    /// environment, depending on whether the marker is present.
    fn run(self, setup: impl FnOnce(&TempDir) -> std::path::PathBuf, child: impl FnOnce()) {
        if std::env::var_os(self.marker).is_some() {
            child();
            return;
        }
        let dir = TempDir::new().expect("tempdir");
        let config = setup(&dir);
        let exe = std::env::current_exe().expect("current test binary");
        let mut command = loader_child(&exe, self.test_name, &config);
        for (key, value) in self.extra_env {
            command.env(key, value);
        }
        let output = command
            .env(self.marker, "1")
            .output()
            .expect("spawn the loader child");
        assert_child_succeeds(&output);
    }
}

/// Writes `contents` to `name` in `dir`.
fn write_fixture(dir: &TempDir, name: &str, contents: &str) -> std::io::Result<()> {
    let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf())
        .map_err(|path| std::io::Error::other(format!("non-UTF-8 path: {}", path.display())))?;
    let handle = cap_std::fs_utf8::Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
    handle.write(name, contents)
}

/// Writes a TOML configuration and returns its selected path.
fn write_toml_config(dir: &TempDir, contents: &str) -> std::path::PathBuf {
    write_fixture(dir, CONFIG_FILE_NAME, contents).expect("write config");
    dir.path().join(CONFIG_FILE_NAME)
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

/// Runs a probe that writes `case.contents` and expects one volume ID.
fn run_volume_id_probe(case: VolumeIdCase) {
    Probe {
        test_name: case.test_name,
        marker: case.marker,
        extra_env: case.extra_env,
    }
    .run(
        |dir| write_toml_config(dir, case.contents),
        || {
            let loaded = load_scaleway_in_child();
            assert_eq!(
                loaded.default_volume_id.as_deref(),
                Some(case.expected),
                "the loader must resolve {}",
                case.expected
            );
        },
    );
}

/// Loads the Scaleway configuration in a child process.
fn load_scaleway_in_child() -> ScalewayConfig {
    ScalewayConfig::load_without_cli_args().expect("child config loads")
}

/// Loads the init configuration in a child process.
fn load_init_in_child() -> InitConfig {
    load_init_config_without_cli_args().expect("child init config loads")
}

/// Scenario: the complete loader reads a file with both volume locations.
///
/// Invariant: the root-level value the loader reads wins over the legacy
/// `[scaleway]` section an earlier release wrote.
#[test]
fn the_complete_loader_prefers_the_root_value_over_the_legacy_section() {
    run_volume_id_probe(VolumeIdCase {
        test_name: "the_complete_loader_prefers_the_root_value_over_the_legacy_section",
        marker: ROOT_CHILD_MARKER,
        contents: concat!(
            "default_volume_id = \"root-value\"\n",
            "[scaleway]\n",
            "default_volume_id = \"section-value\"\n",
        ),
        extra_env: &[],
        expected: "root-value",
    });
}

/// Scenario: the complete loader reads a root-level volume ID from YAML.
///
/// Invariant: the derived loader accepts YAML and reports the root-level
/// `default_volume_id`; the TOML-only store overlay contributes nothing for
/// that format.
#[test]
fn the_complete_loader_reads_a_yaml_volume_id() {
    Probe {
        test_name: "the_complete_loader_reads_a_yaml_volume_id",
        marker: YAML_CHILD_MARKER,
        extra_env: &[],
    }
    .run(
        |dir| {
            write_fixture(dir, YAML_FILE_NAME, "default_volume_id: file-value\n")
                .expect("write config");
            dir.path().join(YAML_FILE_NAME)
        },
        || {
            let loaded = load_scaleway_in_child();
            assert_eq!(
                loaded.default_volume_id.as_deref(),
                Some("file-value"),
                "the complete loader must read the YAML volume ID"
            );
        },
    );
}

/// Scenario: the complete loader matches a lowercase environment key.
///
/// Invariant: the loader resolves the environment value instead of the file,
/// so the section overlay must not replace it with the file's ID.
#[test]
fn the_complete_loader_lets_a_lowercase_environment_id_win_over_the_file() {
    run_volume_id_probe(VolumeIdCase {
        test_name: "the_complete_loader_lets_a_lowercase_environment_id_win_over_the_file",
        marker: LOWERCASE_ENV_CHILD_MARKER,
        contents: concat!(
            "default_volume_id = \"file-value\"\n",
            "[scaleway]\n",
            "default_volume_id = \"section-value\"\n",
        ),
        extra_env: &[("scw_default_volume_id", "env-value")],
        expected: "env-value",
    });
}

/// Scenario: a blank mixed-case environment value is still an environment layer.
///
/// Invariant: the section overlay must not replace the environment's blank
/// value with the file's volume ID.
#[test]
fn the_complete_loader_keeps_a_blank_mixed_case_environment_id() {
    Probe {
        test_name: "the_complete_loader_keeps_a_blank_mixed_case_environment_id",
        marker: BLANK_ENV_CHILD_MARKER,
        extra_env: &[("Scw_Default_Volume_Id", "   ")],
    }
    .run(
        |dir| write_toml_config(dir, "default_volume_id = \"file-value\"\n"),
        || {
            let loaded = load_scaleway_in_child();
            assert_ne!(
                loaded.default_volume_id.as_deref(),
                Some("file-value"),
                "a blank environment value must not fall back to the file"
            );
            assert!(
                loaded
                    .default_volume_id
                    .as_deref()
                    .is_none_or(|id| id.trim().is_empty()),
                "unexpected loaded ID: {:?}",
                loaded.default_volume_id
            );
        },
    );
}

/// Scenario: `MRIYA_CONFIG_PATH` selects a symlinked configuration file.
///
/// Invariant: the read-only legacy lookup follows the link the loader already
/// followed, instead of refusing the configuration before provisioning.
#[cfg(unix)]
#[test]
fn the_complete_loader_reads_the_legacy_id_through_a_symlink() {
    Probe {
        test_name: "the_complete_loader_reads_the_legacy_id_through_a_symlink",
        marker: SYMLINK_CHILD_MARKER,
        extra_env: &[],
    }
    .run(
        |dir| {
            write_fixture(
                dir,
                "real.toml",
                "[scaleway]\ndefault_volume_id = \"linked-section\"\n",
            )
            .expect("write real config");
            let link = dir.path().join(CONFIG_FILE_NAME);
            std::os::unix::fs::symlink(dir.path().join("real.toml"), &link)
                .expect("symlink config");
            link
        },
        || {
            let loaded = load_scaleway_in_child();
            assert_eq!(
                loaded.default_volume_id.as_deref(),
                Some("linked-section"),
                "a symlinked configuration must remain readable"
            );
        },
    );
}

/// Scenario: an invalid root init value is overridden by an `[init]` value.
///
/// Invariant: the documented `[init]` precedence is resolved before the typed
/// root value is decoded, so the section value is used.
#[test]
fn the_complete_loader_accepts_an_init_section_over_an_invalid_root_value() {
    Probe {
        test_name: "the_complete_loader_accepts_an_init_section_over_an_invalid_root_value",
        marker: INIT_SECTION_CHILD_MARKER,
        extra_env: &[],
    }
    .run(
        |dir| {
            write_toml_config(
                dir,
                concat!(
                    "volume_size_gb = \"bad\"\n",
                    "volume_tier = 17\n",
                    "[init]\n",
                    "volume_size_gb = 42\n",
                    "volume_tier = \"sbs_15k\"\n",
                ),
            )
        },
        || {
            let loaded = load_init_in_child();
            assert_eq!(loaded.volume_size_gb, 42);
            assert_eq!(loaded.volume_tier, "sbs_15k");
        },
    );
}

/// Scenario: a child file overrides root keys while a base file supplies
/// `[init]`.
///
/// Invariant: the `[init]` table inherited through `extends` supplies the
/// effective size and tier even though the child's root keys win over the
/// inherited root keys during composition.
#[test]
fn the_complete_loader_applies_an_inherited_init_section() {
    const BASE_MARKER: &str = "MRIYA_CONFIG_ROUNDTRIP_INHERITED_INIT_CHILD";
    Probe {
        test_name: "the_complete_loader_applies_an_inherited_init_section",
        marker: BASE_MARKER,
        extra_env: &[],
    }
    .run(
        |dir| {
            write_fixture(
                dir,
                "base.toml",
                concat!(
                    "volume_size_gb = 20\n",
                    "volume_tier = \"sbs_5k\"\n",
                    "[init]\n",
                    "volume_size_gb = 42\n",
                    "volume_tier = \"sbs_15k\"\n",
                ),
            )
            .expect("write base config");
            write_toml_config(
                dir,
                concat!(
                    "extends = \"base.toml\"\n",
                    "volume_size_gb = 30\n",
                    "volume_tier = \"sbs_5k\"\n",
                ),
            )
        },
        || {
            let loaded = load_init_in_child();
            assert_eq!(loaded.volume_size_gb, 42);
            assert_eq!(loaded.volume_tier, "sbs_15k");
        },
    );
}

/// Scenario: the root init value is effective and invalid.
///
/// Invariant: an invalid root value still fails when neither the section nor
/// the environment supplies an effective value.
#[test]
fn the_complete_loader_rejects_an_effective_invalid_root_init_value() {
    Probe {
        test_name: "the_complete_loader_rejects_an_effective_invalid_root_init_value",
        marker: INIT_ROOT_ERROR_CHILD_MARKER,
        extra_env: &[],
    }
    .run(
        |dir| write_toml_config(dir, "volume_size_gb = \"bad\"\n"),
        || {
            let error = load_init_config_without_cli_args()
                .expect_err("an effective invalid root value must fail");
            assert!(
                error
                    .to_string()
                    .contains("invalid type: string \"bad\", expected u32"),
                "unexpected error: {error}"
            );
        },
    );
}
