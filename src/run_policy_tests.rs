//! Unit tests for timeout validation and precedence.

use std::{sync::Arc, time::Duration};

use anyhow::{Result, ensure};
use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};
use ortho_config::{MapEnv, SharedEnvSource};
use rstest::{fixture, rstest};
use tempfile::TempDir;

use crate::{run_policy::*, test_helpers::mock_env_with_raw};

/// The environment and discovery sources built for one timeout test.
struct TimeoutFixture {
    /// Keeps the temporary working directory alive.
    temp: TempDir,
    /// Environment supplying `MRIYA_RUN_TIMEOUT_SECONDS`.
    env: mockable::MockEnv,
    /// Discovery source for configuration-file selection.
    discovery_env: SharedEnvSource,
}

/// Builds an isolated environment and working directory.
///
/// The named timeout read and configuration discovery share one variable
/// table, while discovery also sees the fixture directory as its working
/// directory.
#[fixture]
fn timeout_fixture() -> Result<TimeoutFixture> {
    let temp = TempDir::new()?;
    let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .map_err(|path| anyhow::anyhow!("non-UTF-8 tempdir: {}", path.display()))?;
    let home = root.join("home");
    Dir::create_ambient_dir_all(&home, ambient_authority())?;
    let mut map = MapEnv::new().with_current_dir(root.as_std_path());
    map = map.with_var("HOME", home.as_str());
    map = map.with_var("XDG_CONFIG_HOME", home.as_str());
    map = map.with_var("XDG_CONFIG_DIRS", home.as_str());
    map = map.with_var("MRIYA_CONFIG_PATH", "");
    let env = mock_env_with_raw(|_| Err(std::env::VarError::NotPresent));
    Ok(TimeoutFixture {
        temp,
        env,
        discovery_env: Arc::new(map),
    })
}

/// Writes a file into the fixture root.
fn write(root: &TempDir, name: &str, contents: &str) -> Result<()> {
    let path = Utf8PathBuf::from_path_buf(root.path().to_path_buf())
        .map_err(|path| anyhow::anyhow!("non-UTF-8 tempdir: {}", path.display()))?;
    let dir = Dir::open_ambient_dir(path, ambient_authority())?;
    dir.write(name, contents)?;
    Ok(())
}

#[rstest]
fn default_timeout_is_one_hour(
    #[from(timeout_fixture)] fixture_result: Result<TimeoutFixture>,
) -> Result<()> {
    let fixture = fixture_result?;
    let timeout = load_run_timeout(None, &fixture.env, fixture.discovery_env)?;
    ensure!(
        timeout.as_duration().as_secs() == 3600,
        "default timeout changed"
    );
    Ok(())
}

#[rstest]
fn file_section_supplies_timeout(
    #[from(timeout_fixture)] fixture_result: Result<TimeoutFixture>,
) -> Result<()> {
    let fixture = fixture_result?;
    write(&fixture.temp, "mriya.toml", "[run]\ntimeout_seconds = 90\n")?;
    let timeout = load_run_timeout(None, &fixture.env, fixture.discovery_env)?;
    ensure!(
        timeout.as_duration().as_secs() == 90,
        "file timeout was {}",
        timeout.as_duration().as_secs()
    );
    Ok(())
}

#[rstest]
fn root_level_timeout_key_is_ignored(
    #[from(timeout_fixture)] fixture_result: Result<TimeoutFixture>,
) -> Result<()> {
    let fixture = fixture_result?;
    write(&fixture.temp, "mriya.toml", "timeout_seconds = 90\n")?;
    let timeout = load_run_timeout(None, &fixture.env, fixture.discovery_env)?;
    ensure!(
        timeout.as_duration().as_secs() == 3600,
        "default timeout changed"
    );
    Ok(())
}

#[rstest]
fn environment_overrides_file(
    #[from(timeout_fixture)] fixture_result: Result<TimeoutFixture>,
) -> Result<()> {
    let fixture = fixture_result?;
    write(&fixture.temp, "mriya.toml", "[run]\ntimeout_seconds = 90\n")?;
    let timeout = load_run_timeout(
        None,
        &mock_env_with_raw(|_| Ok(String::from("120"))),
        fixture.discovery_env,
    )?;
    ensure!(
        timeout.as_duration().as_secs() == 120,
        "environment timeout was {}",
        timeout.as_duration().as_secs()
    );
    Ok(())
}

#[rstest]
fn cli_overrides_environment(
    #[from(timeout_fixture)] fixture_result: Result<TimeoutFixture>,
) -> Result<()> {
    let fixture = fixture_result?;
    write(&fixture.temp, "mriya.toml", "[run]\ntimeout_seconds = 90\n")?;
    let timeout = load_run_timeout(
        Some("45"),
        &mock_env_with_raw(|_| Ok(String::from("120"))),
        fixture.discovery_env,
    )?;
    ensure!(
        timeout.as_duration().as_secs() == 45,
        "command-line timeout was {}",
        timeout.as_duration().as_secs()
    );
    Ok(())
}

#[rstest]
fn zero_and_unparsable_values_are_rejected(
    #[from(timeout_fixture)] fixture_result: Result<TimeoutFixture>,
) -> Result<()> {
    let fixture = fixture_result?;
    ensure!(
        RunTimeout::from_seconds(0) == Err(RunTimeoutError::Zero),
        "zero must be rejected by the constructor"
    );
    ensure!(
        matches!(
            load_run_timeout(Some("0"), &fixture.env, fixture.discovery_env.clone()),
            Err(RunTimeoutError::Zero)
        ),
        "zero must be rejected"
    );
    ensure!(
        matches!(
            load_run_timeout(Some("abc"), &fixture.env, fixture.discovery_env.clone()),
            Err(RunTimeoutError::InvalidValue { .. })
        ),
        "non-numeric input must be rejected"
    );
    ensure!(
        matches!(
            load_run_timeout(Some(""), &fixture.env, fixture.discovery_env),
            Err(RunTimeoutError::InvalidValue { .. })
        ),
        "blank input must be rejected"
    );
    Ok(())
}

#[rstest]
fn blank_environment_value_falls_through_to_file(
    #[from(timeout_fixture)] fixture_result: Result<TimeoutFixture>,
) -> Result<()> {
    let fixture = fixture_result?;
    write(&fixture.temp, "mriya.toml", "[run]\ntimeout_seconds = 90\n")?;
    let timeout = load_run_timeout(
        None,
        &mock_env_with_raw(|_| Ok(String::from("   "))),
        fixture.discovery_env,
    )?;
    ensure!(
        timeout.as_duration().as_secs() == 90,
        "blank environment value should fall through to the file: {}",
        timeout.as_duration().as_secs()
    );
    Ok(())
}

#[rstest]
fn undecodable_environment_value_is_rejected(
    #[from(timeout_fixture)] fixture_result: Result<TimeoutFixture>,
) -> Result<()> {
    let fixture = fixture_result?;
    let Err(error) = load_run_timeout(
        None,
        &mock_env_with_raw(|_| Err(std::env::VarError::NotUnicode("bad".into()))),
        fixture.discovery_env,
    ) else {
        anyhow::bail!("an undecodable value must not fall through");
    };
    ensure!(
        matches!(error, RunTimeoutError::InvalidValue { .. }),
        "{error:?}"
    );
    Ok(())
}

#[rstest]
fn invalid_file_value_is_rejected(
    #[from(timeout_fixture)] fixture_result: Result<TimeoutFixture>,
) -> Result<()> {
    let fixture = fixture_result?;
    write(&fixture.temp, "mriya.toml", "[run]\ntimeout_seconds = 0\n")?;
    ensure!(
        matches!(
            load_run_timeout(None, &fixture.env, fixture.discovery_env),
            Err(RunTimeoutError::Zero)
        ),
        "a zero file timeout must be rejected"
    );
    Ok(())
}

#[rstest]
fn non_numeric_file_value_is_rejected(
    #[from(timeout_fixture)] fixture_result: Result<TimeoutFixture>,
) -> Result<()> {
    let fixture = fixture_result?;
    write(
        &fixture.temp,
        "mriya.toml",
        "[run]\ntimeout_seconds = \"nope\"\n",
    )?;
    ensure!(
        matches!(
            load_run_timeout(None, &fixture.env, fixture.discovery_env),
            Err(RunTimeoutError::Config { .. })
        ),
        "a non-numeric file timeout must be rejected"
    );
    Ok(())
}

#[rstest]
fn unrepresentable_timeout_and_deadline_are_rejected() -> Result<()> {
    ensure!(
        RunTimeout::from_seconds(MAX_RUN_TIMEOUT_SECONDS + 1)
            == Err(RunTimeoutError::Unrepresentable),
        "a timeout above the fixed maximum must be rejected"
    );
    ensure!(
        RunTimeout::from_seconds(MAX_RUN_TIMEOUT_SECONDS)?
            .as_duration()
            .as_secs()
            == MAX_RUN_TIMEOUT_SECONDS,
        "the largest accepted timeout must be kept intact"
    );
    // A duration of `Duration::MAX` is unrepresentable from any `Instant`, so
    // the deadline check cannot depend on the host clock range.
    let huge = RunTimeout {
        duration: Duration::MAX,
    };
    ensure!(
        huge.deadline_from_tokio(tokio::time::Instant::now())
            == Err(RunTimeoutError::Unrepresentable),
        "a deadline beyond the representable instant must be rejected"
    );
    Ok(())
}

#[rstest]
fn process_source_honours_a_valid_cli_timeout() -> Result<()> {
    let timeout = load_run_timeout_from_process(Some("45"))?;
    ensure!(timeout.as_duration().as_secs() == 45, "{timeout:?}");
    Ok(())
}

#[rstest]
fn run_table_shape_errors_and_missing_timeout_are_reported(
    #[from(timeout_fixture)] fixture_result: Result<TimeoutFixture>,
) -> Result<()> {
    let fixture = fixture_result?;
    write(&fixture.temp, "mriya.toml", "run = 7\n")?;
    ensure!(
        matches!(
            load_run_timeout(None, &fixture.env, fixture.discovery_env.clone()),
            Err(RunTimeoutError::Config { .. })
        ),
        "a non-table run section must be rejected"
    );
    write(&fixture.temp, "mriya.toml", "[run]\nother = 1\n")?;
    let timeout = load_run_timeout(None, &fixture.env, fixture.discovery_env)?;
    ensure!(
        timeout.as_duration().as_secs() == 3600,
        "a run table without timeout_seconds uses the default"
    );
    Ok(())
}

#[rstest]
fn an_unloadable_configuration_is_reported_as_a_config_error(
    #[from(timeout_fixture)] fixture_result: Result<TimeoutFixture>,
) -> Result<()> {
    let fixture = fixture_result?;
    write(&fixture.temp, "mriya.toml", "[run\ntimeout_seconds = 5\n")?;
    ensure!(
        matches!(
            load_run_timeout(None, &fixture.env, fixture.discovery_env),
            Err(RunTimeoutError::Config { .. })
        ),
        "a malformed configuration file must be reported"
    );
    Ok(())
}

/// The pure resolver applies CLI over environment over file over default
/// without reading any environment or file.
#[rstest]
#[case::cli_wins(Some("15"), Some(30), Some(90), 15)]
#[case::environment_wins(None, Some(30), Some(90), 30)]
#[case::file_is_used_without_others(None, None, Some(90), 90)]
#[case::default_when_none_supply_a_value(None, None, None, 3600)]
fn resolve_run_timeout_applies_precedence(
    #[case] cli: Option<&str>,
    #[case] environment_seconds: Option<u64>,
    #[case] file_seconds: Option<u64>,
    #[case] expected: u64,
) -> Result<()> {
    let environment = environment_seconds
        .map(RunTimeout::from_seconds)
        .transpose()?;
    let resolved = resolve_run_timeout(cli, environment, file_seconds)?;
    ensure!(
        resolved.as_duration().as_secs() == expected,
        "expected {expected}s, got {resolved:?}"
    );
    Ok(())
}

/// The pure resolver still rejects an invalid CLI value and a zero file value.
#[test]
fn resolve_run_timeout_rejects_invalid_sources() {
    for result in [
        resolve_run_timeout(Some("soon"), None, Some(60)),
        resolve_run_timeout(Some("0"), None, None),
        resolve_run_timeout(None, None, Some(0)),
    ] {
        assert!(
            result.is_err(),
            "an invalid timeout source must be rejected: {result:?}"
        );
    }
}
