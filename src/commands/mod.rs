//! The CLI's command implementations.
//!
//! Each subcommand lives beside its own helpers, while the request-building and
//! manifest-writing helpers shared by `run` and `compare` live here so the two
//! commands cannot drift apart.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use camino::Utf8PathBuf;
use mriya::{
    InstanceRequest,
    ManifestWriter,
    RunManifest,
    RunStatus,
    ScalewayBackend,
    ScalewayConfig,
    SyncConfig,
    Syncer,
    sync::DeadlineCommandRunner,
};

use crate::{CliError, cli::RunOverrides, cli_args::parse_override};

mod compare;
mod init;
mod run;
mod signals;

pub(crate) use compare::exec_compare;
pub(crate) use init::exec_init;
pub(crate) use run::exec_run;
pub(crate) use signals::install_signal_stop;

/// Builds the syncer with the request's lifetime as a per-command bound.
pub(crate) fn build_syncer(
    request: &InstanceRequest,
) -> Result<Syncer<DeadlineCommandRunner>, CliError> {
    let sync_config =
        SyncConfig::load_without_cli_args().map_err(|err| CliError::Config(err.to_string()))?;
    // Every run and comparison carries an expiry, but a library-style request
    // without one still gets a generous bound rather than an unbounded child.
    let deadline = request_deadline(request)?
        .unwrap_or_else(|| Instant::now() + Duration::from_secs(24 * 60 * 60));
    // Interactive SSH may read the terminal for a passphrase, so it must stay
    // in the foreground process group. Batch mode keeps full descendant
    // cleanup under the deadline.
    let runner = DeadlineCommandRunner::new(deadline)
        .with_process_group_isolation(sync_config.ssh_batch_mode);
    let syncer = Syncer::new(sync_config, runner).map_err(|err| CliError::Sync(err.to_string()))?;
    Ok(syncer.with_command_deadline(deadline))
}

/// Returns the current working directory as a UTF-8 path.
pub(crate) fn current_directory() -> Result<Utf8PathBuf, CliError> {
    let cwd = std::env::current_dir().map_err(|err| CliError::Config(err.to_string()))?;
    Utf8PathBuf::from_path_buf(cwd).map_err(|path| CliError::Config(path.display().to_string()))
}

/// Writes a manifest, mapping the failure onto the CLI's error surface.
pub(crate) fn write_manifest(path: &str, manifest: &RunManifest) -> Result<(), CliError> {
    ManifestWriter::new(path)
        .write(manifest)
        .map_err(|err| CliError::Manifest(err.to_string()))
}

/// The manifest-safe description of a staging failure.
///
/// A staging error can quote command output, which the manifest never stores.
/// The full diagnostic belongs in the CLI error instead.
pub(crate) const STAGING_FAILED_MESSAGE: &str = "source staging failed";

/// Returns the manifest status a staging failure records.
///
/// A copy or extraction stopped by the attempt's declared lifetime is an
/// expiry, not a failure, so it is recorded the same way a workload stopped
/// for the same reason is.
pub(crate) const fn staging_status(error: &mriya::provenance::ProvenanceError) -> RunStatus {
    match error {
        mriya::provenance::ProvenanceError::Sync(mriya::sync::SyncError::DeadlineExceeded {
            ..
        }) => RunStatus::Expired,
        _ => RunStatus::Failed,
    }
}

/// Converts the request's absolute expiry into a monotonic deadline.
///
/// A request without an expiry, such as an `init` helper instance, is not
/// bounded here. A system clock that cannot be read is a visible error rather
/// than an absent bound: silently returning `None` would remove the lifetime
/// the operator asked for.
///
/// # Errors
///
/// Returns [`CliError::Config`] when the system clock predates the Unix epoch.
pub(crate) fn request_deadline(request: &InstanceRequest) -> Result<Option<Instant>, CliError> {
    let Some(expires_at) = request.expires_at_unix_seconds else {
        return Ok(None);
    };
    let expires = Duration::from_secs(expires_at);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|err| CliError::Config(format!("the system clock is unavailable: {err}")))?;
    if expires <= now {
        // A declaration that is already past must read as expired, not be
        // rounded up into a fresh one-second budget.
        return Ok(Instant::now().checked_sub(Duration::from_secs(1)));
    }
    let remaining = expires.checked_sub(now).ok_or_else(|| {
        CliError::Config(String::from(
            "the declared lifetime cannot be represented as a duration",
        ))
    })?;
    Ok(Instant::now().checked_add(remaining))
}

/// Builds the Scaleway backend and its default instance request, then
/// applies the command-line overrides to that request.
///
/// For example, with no overrides the request carries the configured defaults,
/// while `--instance-type DEV1-M` replaces only the instance type.
pub(crate) fn build_backend_and_request(
    overrides: &RunOverrides,
) -> Result<(ScalewayBackend, InstanceRequest), CliError> {
    let scaleway_config =
        ScalewayConfig::load_without_cli_args().map_err(|err| CliError::Config(err.to_string()))?;
    build_backend_and_request_with(&scaleway_config, overrides, &mockable::DefaultEnv)
}

/// Builds the backend and its default instance request from configuration and
/// environment that have already been resolved, then applies the command-line
/// overrides.
///
/// Loading is split from building so a test can supply both inputs without
/// reading the process environment, matching `ScalewayConfig::as_request` and
/// `as_request_with_env`. The environment reaches every read on the way to the
/// request: `MRIYA_TEST_RUN_ID` for resource tagging during backend
/// construction, and `HOME` for a `~/` cloud-init path in both the configured
/// file and the command-line flag. For example, a test passes the documented
/// defaults and a `MockEnv` and asserts the request the binary would send,
/// while production passes what `ScalewayConfig::load_without_cli_args` and
/// `DefaultEnv` resolved.
pub(crate) fn build_backend_and_request_with(
    scaleway_config: &ScalewayConfig,
    overrides: &RunOverrides,
    env: &impl mockable::Env,
) -> Result<(ScalewayBackend, InstanceRequest), CliError> {
    // An explicit CLI cloud-init source replaces the configured one, so the
    // configured file must not be read (or fail) first.
    let mut effective = scaleway_config.clone();
    if overrides.cloud_init.is_some() || overrides.cloud_init_file.is_some() {
        effective.cloud_init_user_data = None;
        effective.cloud_init_user_data_file = None;
    }
    let backend = ScalewayBackend::new_with_env(effective, env)
        .map_err(|err| CliError::Backend(err.to_string()))?;
    let mut request = backend
        .default_request_with_env(env)
        .map_err(|err| CliError::Backend(err.to_string()))?;
    apply_instance_overrides_with(&mut request, overrides, env)?;
    let minutes = max_lifetime_minutes(scaleway_config, overrides.max_lifetime_minutes)?;
    apply_expiry(&mut request, minutes)?;
    Ok((backend, request))
}

/// Resolves and validates the configured or overridden lifetime.
///
/// # Errors
///
/// Returns [`CliError::InvalidOverride`] when the override is outside the
/// accepted one-minute to one-day range.
pub(crate) fn max_lifetime_minutes(
    scaleway_config: &ScalewayConfig,
    override_minutes: Option<u32>,
) -> Result<u32, CliError> {
    let minutes = override_minutes.unwrap_or(scaleway_config.max_lifetime_minutes);
    if !(1..=1440).contains(&minutes) {
        return Err(CliError::InvalidOverride {
            field: "--max-lifetime-minutes",
            message: String::from("must be between 1 and 1440"),
        });
    }
    Ok(minutes)
}

/// Generates the run identifier and absolute expiry the provider tags carry.
///
/// The identifier is created before provisioning so the create request can
/// carry it. The request's expiry is the deadline the local command gate
/// enforces; `ScalewayBackend` adds a fixed grace period when it writes the
/// provider tag, so a sweep cannot race the process's own teardown.
/// # Errors
///
/// Returns [`CliError::Config`] when the system clock predates the Unix epoch.
pub(crate) fn apply_expiry(request: &mut InstanceRequest, minutes: u32) -> Result<(), CliError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|err| CliError::Config(format!("the system clock is unavailable: {err}")))?
        .as_secs();
    apply_expiry_at(request, minutes, now);
    Ok(())
}

/// Applies the run identifier and expiry relative to `now_unix`.
///
/// `expires_at_unix_seconds` is the deadline the local process enforces; the
/// provider tag carries that value plus the adapter's grace period.
pub(crate) fn apply_expiry_at(request: &mut InstanceRequest, minutes: u32, now_unix: u64) {
    let expires = now_unix.saturating_add(u64::from(minutes).saturating_mul(60));
    request.run_id = Some(mriya::provenance::run_id());
    request.expires_at_unix_seconds = Some(expires);
}

/// Applies `--instance-type`, `--image`, and cloud-init flags to `request`.
///
/// Only flags that were supplied change the request. The cloud-init flags
/// replace any user-data from configuration.
///
/// For example, passing only `--image` changes the image label and leaves the
/// instance type untouched, while `--instance-type "  "` returns
/// [`CliError::InvalidOverride`] naming that flag.
pub(crate) fn apply_instance_overrides_with(
    request: &mut InstanceRequest,
    overrides: &RunOverrides,
    env: &impl mockable::Env,
) -> Result<(), CliError> {
    if let Some(instance_type) = overrides.instance_type.as_deref() {
        request.instance_type = parse_override("--instance-type", instance_type)?;
    }

    if let Some(image) = overrides.image.as_deref() {
        request.image_label = parse_override("--image", image)?;
    }

    if overrides.cloud_init.is_some() || overrides.cloud_init_file.is_some() {
        request.cloud_init_user_data = resolve_cloud_init_for_run_with(overrides, env)?;
    }

    Ok(())
}

/// Resolves the cloud-init flags into user-data, rewording each failure in
/// terms of the CLI flag names.
///
/// A `~/` path expands through `env`, so the caller controls where `HOME`
/// comes from. For example, `--cloud-init "#cloud-config"` yields that
/// payload, while passing both `--cloud-init` and `--cloud-init-file` returns
/// [`CliError::InvalidCloudInit`] naming both flags.
pub(crate) fn resolve_cloud_init_for_run_with(
    overrides: &RunOverrides,
    env: &impl mockable::Env,
) -> Result<Option<String>, CliError> {
    mriya::cloud_init::resolve_cloud_init_user_data_with_env(
        overrides.cloud_init.as_deref(),
        overrides.cloud_init_file.as_deref(),
        env,
    )
    .map_err(|err| match err {
        mriya::cloud_init::CloudInitError::BothProvided => CliError::InvalidCloudInit(
            String::from("provide only one of --cloud-init or --cloud-init-file"),
        ),
        mriya::cloud_init::CloudInitError::InlineEmpty => {
            CliError::InvalidCloudInit(String::from("--cloud-init must not be empty or whitespace"))
        }
        mriya::cloud_init::CloudInitError::FilePathEmpty => CliError::InvalidCloudInit(
            String::from("--cloud-init-file must not be empty or whitespace"),
        ),
        mriya::cloud_init::CloudInitError::FileEmpty => {
            CliError::InvalidCloudInit(String::from("--cloud-init-file must not be empty"))
        }
        mriya::cloud_init::CloudInitError::FileRead { path, message } => {
            CliError::InvalidCloudInit(format!(
                "failed to read --cloud-init-file {path}: {message}"
            ))
        }
        mriya::cloud_init::CloudInitError::HomeUnavailable { path } => {
            CliError::InvalidCloudInit(format!(
                concat!(
                    "cannot expand --cloud-init-file {path}: HOME is set to a value that is ",
                    "not valid UTF-8; set HOME to a UTF-8 directory or pass an absolute path"
                ),
                path = path
            ))
        }
    })
}
