//! `[init]` section precedence tests for configuration round-trips.
//!
//! These cases exercise the overlay that reads `[init]` keys directly, after
//! the derived loader has resolved root-level values and environment overrides.

use mriya::{InitConfig, init_config_with_file_settings};
use rstest::rstest;
use tempfile::TempDir;

use super::{empty_scan_env, store_for, write_config};

/// Root-level `[init]` values the section overlay starts from.
#[derive(Clone, Copy)]
struct RootInit<'a> {
    /// Root volume size in gigabytes.
    size_gb: u32,
    /// Root volume performance tier.
    tier: &'a str,
}

/// Loads `[init]` settings from `contents`, starting from `root`, so a case
/// can observe what the section overlay changes.
fn init_settings_with(contents: &str, root: RootInit<'_>) -> Result<InitConfig, String> {
    let dir = TempDir::new().map_err(|error| format!("tempdir: {error}"))?;
    let store = store_for(&dir)?;
    write_config(&dir, contents).map_err(|error| format!("write config: {error}"))?;
    init_config_with_file_settings(
        InitConfig {
            volume_size_gb: root.size_gb,
            volume_tier: root.tier.to_owned(),
        },
        &store,
        &empty_scan_env(),
    )
    .map_err(|error| error.to_string())
}

/// The documented `[init]` precedence, whether or not a root value exists.
///
/// The loader supplies any root value; the overlay then applies the section,
/// so the section size and tier win. One case supplies only the section, the
/// other a conflicting root value, and both exercise the same overlay.
#[rstest]
#[case::section_only(
    concat!(
        "[init]\n",
        "volume_size_gb = 42\n",
        "volume_tier = \"sbs_15k\"\n",
    ),
    20,
    "sbs_5k",
)]
#[case::conflicting_root(
    concat!(
        "volume_size_gb = 30\n",
        "volume_tier = \"sbs_5k\"\n",
        "[init]\n",
        "volume_size_gb = 42\n",
        "volume_tier = \"sbs_15k\"\n",
    ),
    30,
    "sbs_5k",
)]
fn an_init_section_value_wins_over_a_root_value(
    #[case] contents: &str,
    #[case] root_size: u32,
    #[case] root_tier: &str,
) {
    let root = RootInit {
        size_gb: root_size,
        tier: root_tier,
    };
    let loaded = init_settings_with(contents, root).expect("the section overlay should load");
    assert_eq!(loaded.volume_size_gb, 42, "the section size should win");
    assert_eq!(loaded.volume_tier, "sbs_15k", "the section tier should win");
}

/// Regression: an environment override lets the file hold an unusable value.
///
/// The file value is ineffective, so only the effective environment value is
/// validated and applied.
#[rstest]
#[case::size(
    "[init]\nvolume_size_gb = \"bad\"\nvolume_tier = \"sbs_15k\"\n",
    Some(("MRIYA_INIT_VOLUME_SIZE_GB", "7")),
    InitConfig { volume_size_gb: 7, volume_tier: String::from("sbs_5k") },
    InitConfig { volume_size_gb: 7, volume_tier: String::from("sbs_15k") },
)]
#[case::negative_size(
    "[init]\nvolume_size_gb = -1\n",
    Some(("MRIYA_INIT_VOLUME_SIZE_GB", "20")),
    InitConfig { volume_size_gb: 20, volume_tier: String::from("sbs_5k") },
    InitConfig { volume_size_gb: 20, volume_tier: String::from("sbs_5k") },
)]
#[case::tier(
    "[init]\nvolume_size_gb = 42\nvolume_tier = 17\n",
    Some(("MRIYA_INIT_VOLUME_TIER", "sbs_15k")),
    InitConfig { volume_size_gb: 20, volume_tier: String::from("sbs_15k") },
    InitConfig { volume_size_gb: 42, volume_tier: String::from("sbs_15k") },
)]
fn an_overridden_invalid_file_value_does_not_block_init(
    #[case] contents: &str,
    #[case] override_var: Option<(&str, &str)>,
    #[case] base: InitConfig,
    #[case] expected: InitConfig,
) {
    let dir = TempDir::new().expect("tempdir");
    let store = store_for(&dir).expect("store");
    write_config(&dir, contents).expect("write config");
    let env = override_var.map_or_else(ortho_config::MapEnv::new, |(key, value)| {
        ortho_config::MapEnv::new().with_var(key, value)
    });
    let loaded = init_config_with_file_settings(base, &store, &env)
        .expect("an overridden invalid file value should not fail");
    assert_eq!(loaded, expected);
}

#[test]
fn an_environment_size_wins_over_the_file() {
    let dir = TempDir::new().expect("tempdir");
    let store = store_for(&dir).expect("store");
    write_config(&dir, "[init]\nvolume_size_gb = 42\n").expect("write config");

    let env = ortho_config::MapEnv::new().with_var("MRIYA_INIT_VOLUME_SIZE_GB", "7");
    let loaded = init_config_with_file_settings(
        InitConfig {
            volume_size_gb: 7,
            volume_tier: String::from("sbs_5k"),
        },
        &store,
        &env,
    )
    .expect("load init config");
    assert_eq!(
        loaded.volume_size_gb, 7,
        "an environment size must win over the file value"
    );
}
