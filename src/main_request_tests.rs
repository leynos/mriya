//! Unit tests for `mriya run` request construction.
//!
//! These tests replace what the CLI behaviour suite used to observe through a
//! feature-gated request dump. They parse a real command line with the real
//! Clap parser and build the request through the same seam the binary uses,
//! supplying both the configuration and the environment so no test reads or
//! mutates the process environment.

use mriya::{BootVolumeRequest, BootVolumeType};

use super::*;

/// The Scaleway secret key a request build needs; the value is never sent.
const DUMMY_SECRET_KEY: &str = "dummy-secret";

/// The Scaleway project ID a request build needs; the value is never sent.
const DUMMY_PROJECT_ID: &str = "11111111-2222-3333-4444-555555555555";

/// Builds the configuration a run with no overrides resolves.
///
/// The values are the defaults `ScalewayConfig` declares, so a request built
/// from this fixture is the request an empty configuration produces. The
/// fixture is explicit rather than loaded so the test reads no process
/// environment variable.
fn default_config() -> ScalewayConfig {
    ScalewayConfig {
        access_key: None,
        secret_key: String::from(DUMMY_SECRET_KEY),
        default_organization_id: None,
        default_project_id: String::from(DUMMY_PROJECT_ID),
        default_zone: String::from("fr-par-1"),
        default_instance_type: String::from("DEV1-S"),
        default_image: String::from("Ubuntu 24.04 Noble Numbat"),
        default_architecture: String::from("x86_64"),
        default_volume_id: None,
        boot_volume_type: None,
        boot_volume_size_gb: None,
        cloud_init_user_data: None,
        cloud_init_user_data_file: None,
        max_lifetime_minutes: 120,
    }
}

/// Parses `args` as a `mriya run` invocation and builds its request.
///
/// Parsing goes through the real Clap definitions and the request through the
/// same builder the binary uses, so a test observes the values a run with
/// `config` and an unset environment would provision.
fn request_from_args(config: &ScalewayConfig, args: &[&str]) -> InstanceRequest {
    let cli = Cli::try_parse_from(args.iter().copied()).expect("the run arguments should parse");
    let Cli::Run(command) = cli else {
        panic!("the arguments should select the run subcommand");
    };
    let (_backend, request) = build_backend_and_request_with(
        config,
        &command.overrides,
        &unset_environment(),
        &FixedExpiryClock(1_700_000_000),
    )
    .expect("the request should build");
    request
}

/// An environment that answers the variables a request build may read and
/// fails the test on any other key.
///
/// `HOME` answers `home` and `MRIYA_TEST_RUN_ID` is unset, which are the only
/// reads the build performs. Failing on anything else is what keeps "the test
/// reads no process environment" true rather than merely intended: a new
/// process-environment read introduced on this path breaks these tests.
fn request_environment(home: Option<&str>) -> mockable::MockEnv {
    let home_value = home.map(str::to_owned);
    let for_raw = home_value.clone();
    let for_string = home_value;
    let mut env = mockable::MockEnv::new();
    env.expect_raw().returning(move |key| match key {
        "HOME" => for_raw.clone().ok_or(std::env::VarError::NotPresent),
        mriya::TEST_RUN_ID_ENV => Err(std::env::VarError::NotPresent),
        other => panic!("unexpected environment read: {other}"),
    });
    env.expect_string().returning(move |key| match key {
        "HOME" => for_string.clone(),
        mriya::TEST_RUN_ID_ENV => None,
        other => panic!("unexpected environment read: {other}"),
    });
    env
}

/// An environment with no `HOME` and no test run identifier.
fn unset_environment() -> mockable::MockEnv { request_environment(None) }

#[test]
fn run_request_uses_the_configured_defaults() {
    let request = request_from_args(&default_config(), &["mriya", "run", "--", "echo", "ok"]);

    assert_eq!(request.instance_type, "DEV1-S");
    assert_eq!(request.image_label, "Ubuntu 24.04 Noble Numbat");
    assert_eq!(
        request.cloud_init_user_data, None,
        "a run without a cloud-init flag must request no user-data"
    );
}

#[test]
fn run_request_carries_inline_cloud_init_user_data() {
    let request = request_from_args(
        &default_config(),
        &["mriya", "run", "--cloud-init", "userdata-123", "--", "echo"],
    );

    assert_eq!(
        request.cloud_init_user_data.as_deref(),
        Some("userdata-123")
    );
}

#[test]
fn run_request_expands_a_tilde_cloud_init_file_through_the_injected_home() {
    let tmp = tempfile::TempDir::new().expect("a temporary home should be created");
    let home_path = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf())
        .expect("the temporary home path should be UTF-8");
    // The capability handle roots the fixture inside the temporary home, which
    // is also the only directory the expansion may read.
    cap_std::fs_utf8::Dir::open_ambient_dir(&home_path, cap_std::ambient_authority())
        .expect("the temporary home should open")
        .write("user-data.txt", "tilde-user-data")
        .expect("the tilde fixture should be written");
    let home = home_path.as_str().to_owned();
    let args = [
        "mriya",
        "run",
        "--cloud-init-file",
        "~/user-data.txt",
        "--",
        "echo",
    ];

    let cli = Cli::try_parse_from(args).expect("the run arguments should parse");
    let Cli::Run(command) = cli else {
        panic!("the arguments should select the run subcommand");
    };
    let (_backend, request) = build_backend_and_request_with(
        &default_config(),
        &command.overrides,
        &request_environment(Some(&home)),
        &FixedExpiryClock(1_700_000_000),
    )
    .expect("the request should build");

    assert_eq!(
        request.cloud_init_user_data.as_deref(),
        Some("tilde-user-data"),
        "the tilde path must expand through the injected HOME, not the process environment"
    );
}

#[test]
fn run_request_reads_cloud_init_user_data_from_a_file() {
    let mut file = tempfile::Builder::new()
        .suffix(".txt")
        .tempfile()
        .expect("a cloud-init fixture file should be created");
    // The fully qualified call keeps the fixture write independent of any
    // `Write` binding in scope in this module.
    std::io::Write::write_all(&mut file, b"file-user-data")
        .expect("the cloud-init fixture should be written");
    let path = file
        .path()
        .to_str()
        .expect("the fixture path should be UTF-8")
        .to_owned();

    // An absolute path reads no environment variable: tilde expansion consults
    // HOME only for a path that starts with `~/`.
    let request = request_from_args(
        &default_config(),
        &[
            "mriya",
            "run",
            "--cloud-init-file",
            path.as_str(),
            "--",
            "echo",
        ],
    );

    assert_eq!(
        request.cloud_init_user_data.as_deref(),
        Some("file-user-data")
    );
}

#[test]
fn run_request_applies_instance_type_and_image_overrides() {
    let request = request_from_args(
        &default_config(),
        &[
            "mriya",
            "run",
            "--instance-type",
            "DEV1-M",
            "--image",
            "Debian 12 Bookworm",
            "--",
            "echo",
        ],
    );

    assert_eq!(request.instance_type, "DEV1-M");
    assert_eq!(request.image_label, "Debian 12 Bookworm");
}

/// Boot-storage settings from the profile reach the request the run would send.
///
/// The dump-request surface and these assertions cover the same seam: what the
/// binary makes of its configuration. A run with no boot settings asks for the
/// backend's compatibility default rather than inventing a type.
#[test]
fn run_request_carries_the_configured_boot_volume() {
    let config = ScalewayConfig {
        boot_volume_type: Some(String::from("sbs_volume")),
        boot_volume_size_gb: Some(25),
        ..default_config()
    };

    let request = request_from_args(&config, &["mriya", "run", "--", "echo", "ok"]);

    assert_eq!(request.boot_volume.volume_type, Some(BootVolumeType::Sbs));
    assert_eq!(request.boot_volume.size_gb, Some(25));
    assert_eq!(request.volume_id, None, "no cache volume was configured");
}

/// A run with no boot settings leaves both unset for the backend to default.
#[test]
fn run_request_leaves_unset_boot_volume_unset() {
    let request = request_from_args(&default_config(), &["mriya", "run", "--", "echo", "ok"]);

    assert_eq!(request.boot_volume, BootVolumeRequest::default());
    assert!(request.boot_volume.is_unset());
}

#[test]
fn run_parses_a_manifest_and_lifetime_override() {
    let cli = Cli::try_parse_from([
        "mriya",
        "run",
        "--manifest",
        "run.json",
        "--max-lifetime-minutes",
        "30",
        "--",
        "echo",
        "ok",
    ])
    .expect("the run arguments should parse");
    let Cli::Run(command) = cli else {
        panic!("the arguments should select the run subcommand");
    };

    assert_eq!(command.manifest.as_deref(), Some("run.json"));
    assert_eq!(command.overrides.max_lifetime_minutes, Some(30));
}

#[test]
fn a_lifetime_override_outside_the_range_is_rejected() {
    let config = default_config();

    assert!(crate::commands::max_lifetime_minutes(&config, Some(0)).is_err());
    assert!(crate::commands::max_lifetime_minutes(&config, Some(1441)).is_err());
    assert_eq!(
        crate::commands::max_lifetime_minutes(&config, Some(60)).ok(),
        Some(60)
    );
}

#[test]
fn expiry_sets_a_run_id_and_advances_by_the_requested_minutes() {
    let mut request = request_from_args(&default_config(), &["mriya", "run", "--", "echo"]);
    // Start from an unstamped request so a no-op implementation cannot pass.
    request.run_id = None;
    request.expires_at_unix_seconds = None;
    let before = 1_700_000_000_u64;

    crate::commands::apply_expiry_at(&mut request, 60, before, String::from("run-fixed"));

    assert_eq!(
        request.run_id.as_deref(),
        Some("run-fixed"),
        "the supplied run identifier must be stored verbatim"
    );
    assert_eq!(
        request.expires_at_unix_seconds,
        Some(before + 3_600),
        "sixty minutes must add exactly 3,600 seconds"
    );
}

/// A clock reporting a fixed Unix second.
struct FixedExpiryClock(u64);

impl mriya::provenance::Clock for FixedExpiryClock {
    fn now_rfc3339(&self) -> String { String::from("2026-01-01T00:00:00Z") }

    fn now_unix_seconds(&self) -> Result<u64, mriya::provenance::ClockError> { Ok(self.0) }
}

/// A clock that cannot be read.
struct FailingExpiryClock;

impl mriya::provenance::Clock for FailingExpiryClock {
    fn now_rfc3339(&self) -> String { String::from("2026-01-01T00:00:00Z") }

    fn now_unix_seconds(&self) -> Result<u64, mriya::provenance::ClockError> {
        Err(mriya::provenance::ClockError::new("clock failure"))
    }
}

#[test]
fn expiry_reads_the_injected_clock_and_run_identifier() {
    let mut request = request_from_args(&default_config(), &["mriya", "run", "--", "echo"]);
    request.run_id = None;
    request.expires_at_unix_seconds = None;

    crate::commands::apply_expiry(
        &mut request,
        15,
        &FixedExpiryClock(1_700_000_000),
        String::from("run-injected"),
    )
    .expect("the fixed clock should be readable");

    assert_eq!(request.run_id.as_deref(), Some("run-injected"));
    assert_eq!(request.expires_at_unix_seconds, Some(1_700_000_900));
}

#[test]
fn expiry_refuses_a_clock_failure_rather_than_leaving_the_run_unbounded() {
    let mut request = request_from_args(&default_config(), &["mriya", "run", "--", "echo"]);

    let err = crate::commands::apply_expiry(
        &mut request,
        15,
        &FailingExpiryClock,
        String::from("run-injected"),
    )
    .expect_err("a failing clock must be reported");

    assert!(err.to_string().contains("clock"), "{err}");
}

#[test]
fn run_request_override_equal_to_the_default_beats_a_configured_value() {
    let mut config = default_config();
    config.default_instance_type = String::from("DEV1-XL");

    // The supplied value is the documented default, not the configured one.
    // An override that merely restates a default must still replace what the
    // configuration resolved, which is the v0.10.0 rule at the binary seam.
    let request = request_from_args(
        &config,
        &["mriya", "run", "--instance-type", "DEV1-S", "--", "echo"],
    );

    assert_eq!(
        request.instance_type, "DEV1-S",
        "an explicit override equal to the default must beat the configured value"
    );
}

#[test]
fn request_expiry_is_computed_from_the_injected_clock() {
    let cli = Cli::try_parse_from(["mriya", "run", "--", "echo"]).expect("the run should parse");
    let Cli::Run(command) = cli else {
        panic!("the arguments should select the run subcommand");
    };
    let fixed = 1_700_000_000_u64;
    let (_backend, request) = build_backend_and_request_with(
        &default_config(),
        &command.overrides,
        &unset_environment(),
        &FixedExpiryClock(fixed),
    )
    .expect("the request should build");

    assert_eq!(
        request.expires_at_unix_seconds,
        Some(fixed + u64::from(default_config().max_lifetime_minutes) * 60),
        "the expiry must be computed from the injected clock, not the process clock"
    );
}
