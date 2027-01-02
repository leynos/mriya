//! Opt-in live verification of the ephemeral SSH access route.
//!
//! This suite provisions a real instance with `ssh_access = ephemeral`, runs
//! `whoami` as `ubuntu` and then as `root` with the same generated key, and
//! asserts that the temporary key directory is removed after teardown. The
//! suite is gated on `MRIYA_RUN_SCALEWAY_TESTS` and skips when credentials are
//! absent or the provider refuses the create with `permissions_denied`.
//!
//! The local `ssh` client is wrapped so the live check cannot succeed by
//! falling back to the developer's SSH configuration or agent. The wrapper
//! passes `-F /dev/null` and unsets `SSH_AUTH_SOCK`; the ephemeral
//! preparation supplies `IdentitiesOnly=yes` and the generated identity.

#![cfg(unix)]

use std::sync::{Arc, LazyLock};

use camino::Utf8PathBuf;
use cap_std::{
    ambient_authority,
    fs::{Permissions, PermissionsExt as _},
    fs_utf8::Dir,
};
use mockable::{DefaultEnv, Env};
use mriya::{
    Backend,
    RunOrchestrator,
    ScalewayBackend,
    ScalewayConfig,
    ssh_access::PreparedAccess,
    sync::{ProcessCommandRunner, RemoteCommandOutput, SyncConfig, Syncer},
};
use rstest::fixture;
use rstest_bdd::skip;
use rstest_bdd_macros::{given, scenario, then, when};
use tempfile::TempDir;
use tokio::runtime::Runtime;

#[path = "common/scaleway_live.rs"]
mod scaleway_live;

use scaleway_live::{Gated, scaleway_integration_enabled};

static RUNTIME: LazyLock<Result<Runtime, std::io::Error>> = LazyLock::new(Runtime::new);

/// Script that isolates the SSH client from the developer's environment.
///
/// `env -u SSH_AUTH_SOCK` removes the agent socket even if the test process
/// inherited one, and `-F /dev/null` ignores `~/.ssh/config`. The remaining
/// arguments come from Mriya, including the generated identity and
/// `IdentitiesOnly=yes`.
const ISOLATED_SSH_WRAPPER: &str = concat!(
    "#!/bin/sh\n",
    "exec env -u SSH_AUTH_SOCK ssh -F /dev/null \"$@\"\n",
);

/// Everything one live run needs, prepared once per scenario.
#[derive(Clone)]
struct LiveContext {
    /// Backend under test, tagged with the test-run identifier.
    backend: ScalewayBackend,
    /// Ephemeral sync configuration using the isolated `ssh` wrapper.
    sync_config: SyncConfig,
    /// Workspace directory synchronized to the instance.
    source_dir: Arc<TempDir>,
    /// Holds the `ssh` wrapper for the scenario's lifetime.
    _wrapper_dir: Arc<TempDir>,
}

/// Builds the live context, or returns the reason the scenario must skip.
fn build_live_context() -> Result<LiveContext, String> {
    if !scaleway_integration_enabled() {
        return Err(String::from(
            "Scaleway integration tests disabled (set MRIYA_RUN_SCALEWAY_TESTS=1 to enable)",
        ));
    }

    let secret = DefaultEnv
        .raw("SCW_SECRET_KEY")
        .map_err(|err| format!("missing SCW_SECRET_KEY: {err}"))?;
    let project = DefaultEnv
        .raw("SCW_DEFAULT_PROJECT_ID")
        .map_err(|err| format!("missing SCW_DEFAULT_PROJECT_ID: {err}"))?;
    if secret.trim().is_empty() || project.trim().is_empty() {
        return Err(String::from(
            "empty SCW_SECRET_KEY or SCW_DEFAULT_PROJECT_ID",
        ));
    }

    let config = ScalewayConfig::load_without_cli_args()
        .map_err(|err| format!("failed to load config: {err}"))?;
    let backend =
        ScalewayBackend::new(config).map_err(|err| format!("failed to build backend: {err}"))?;

    let wrapper_dir = TempDir::new().map_err(|err| format!("wrapper temp dir: {err}"))?;
    let wrapper_root = Utf8PathBuf::from_path_buf(wrapper_dir.path().to_path_buf())
        .map_err(|path| format!("wrapper path is not UTF-8: {}", path.display()))?;
    let wrapper_relative = "isolated-ssh";
    let dir = Dir::open_ambient_dir(&wrapper_root, ambient_authority())
        .map_err(|err| format!("open wrapper dir: {err}"))?;
    dir.write(wrapper_relative, ISOLATED_SSH_WRAPPER)
        .map_err(|err| format!("write ssh wrapper: {err}"))?;
    dir.set_permissions(wrapper_relative, Permissions::from_mode(0o755))
        .map_err(|err| format!("make ssh wrapper executable: {err}"))?;
    let wrapper_path = wrapper_root.join(wrapper_relative);

    let mut sync_config = SyncConfig::load_without_cli_args()
        .map_err(|err| format!("failed to load sync config: {err}"))?;
    sync_config.ssh_access = mriya::sync::SshAccessSetting::Ephemeral;
    sync_config.ssh_user = String::from("ubuntu");
    sync_config.ssh_identity_file = None;
    sync_config.ssh_bin = wrapper_path.into_string();

    let source_dir = TempDir::new().map_err(|err| format!("source temp dir: {err}"))?;

    Ok(LiveContext {
        backend,
        sync_config,
        source_dir: Arc::new(source_dir),
        _wrapper_dir: Arc::new(wrapper_dir),
    })
}

/// Builds the live context fixture.
#[mriya_test_macros::allow_fixture_expansion_lints]
#[fixture]
fn live_context() -> Gated<LiveContext> { Gated::from(build_live_context()) }

/// What the live scenario observed and asserted on.
struct EphemeralOutcome {
    /// `whoami` run as `ubuntu` through the orchestrator.
    ubuntu: RemoteCommandOutput,
    /// `whoami` run as `root` with the same generated key.
    root: RemoteCommandOutput,
    /// Whether the temporary key directory was removed after teardown.
    key_directory_removed: bool,
}

/// Failure of the live scenario, separating the skip condition.
#[derive(Debug, thiserror::Error)]
enum LiveStepError {
    /// The provider refused the create with `permissions_denied`.
    #[error("permissions denied during ephemeral provisioning: {0}")]
    PermissionsDenied(String),
    /// Any other failure or failed assertion.
    #[error("{0}")]
    Run(String),
}

/// Maps a run error to a live step error, promoting a create refusal only.
///
/// `RunError::Provision` is the variant `execute_phases` returns when
/// `backend.create` fails. A `permissions_denied` that arrives later, from
/// work or teardown, is a real failure rather than a missing-permission skip,
/// because an instance may already exist and be billing.
fn map_run_error<BackendError>(error: &mriya::RunError<BackendError>) -> LiveStepError
where
    BackendError: std::fmt::Display + std::error::Error + 'static,
{
    let message = error.to_string();
    if matches!(error, mriya::RunError::Provision(_)) && message.contains("permissions_denied") {
        LiveStepError::PermissionsDenied(message)
    } else {
        LiveStepError::Run(message)
    }
}

/// Closes prepared access after a failure, keeping any cleanup error visible.
fn close_with_error(prepared: PreparedAccess, error: LiveStepError) -> LiveStepError {
    match prepared.close() {
        Ok(()) => error,
        Err(close_error) => {
            LiveStepError::Run(format!("{error}; cleanup also failed: {close_error}"))
        }
    }
}

/// The prepared ephemeral access and both syncers the scenario needs.
struct PreparedScenario {
    /// Ephemeral key guard that removes the key when closed.
    prepared: PreparedAccess,
    /// Syncer configured for the recommended `ubuntu` user.
    ubuntu_syncer: Syncer<ProcessCommandRunner>,
    /// Syncer configured for the `root` user, sharing the generated key.
    root_syncer: Syncer<ProcessCommandRunner>,
    /// Private key path, used to confirm cleanup after teardown.
    key_path: Utf8PathBuf,
}

/// Prepares the ephemeral key, the syncers, and confirms `IdentitiesOnly`.
fn prepare_scenario(
    live: &LiveContext,
    source: &camino::Utf8Path,
) -> Result<PreparedScenario, LiveStepError> {
    let prepared = mriya::ssh_access::prepare(&live.sync_config, source)
        .map_err(|err| LiveStepError::Run(format!("SSH access preparation failed: {err}")))?;
    if !prepared.config().ssh_identities_only {
        return Err(close_with_error(
            prepared,
            LiveStepError::Run(String::from(
                "ephemeral preparation did not enable IdentitiesOnly",
            )),
        ));
    }
    let Some(key_path) = prepared.key().map(|key| key.private_key_path().clone()) else {
        return Err(close_with_error(
            prepared,
            LiveStepError::Run(String::from("ephemeral preparation returned no key")),
        ));
    };
    let ubuntu_syncer = match Syncer::from_prepared(prepared.config().clone(), ProcessCommandRunner)
    {
        Ok(syncer) => syncer,
        Err(error) => {
            return Err(close_with_error(
                prepared,
                LiveStepError::Run(format!("syncer init failed: {error}")),
            ));
        }
    };
    let root_syncer = match root_syncer(&prepared) {
        Ok(syncer) => syncer,
        Err(error) => return Err(close_with_error(prepared, error)),
    };
    Ok(PreparedScenario {
        prepared,
        ubuntu_syncer,
        root_syncer,
        key_path,
    })
}

/// Builds the syncer used for the `root` probe from the prepared key.
fn root_syncer(prepared: &PreparedAccess) -> Result<Syncer<ProcessCommandRunner>, LiveStepError> {
    let mut root_config = prepared.config().clone();
    root_config.ssh_user = String::from("root");
    Syncer::from_prepared(root_config, ProcessCommandRunner)
        .map_err(|error| LiveStepError::Run(format!("root syncer init failed: {error}")))
}

/// Renders whichever of the three post-provision results failed.
fn render_failures(
    root: &Result<RemoteCommandOutput, String>,
    teardown: &Result<(), String>,
    close: &Result<(), mriya::ssh_access::SshAccessError>,
) -> String {
    let mut failures = Vec::new();
    if let Err(error) = root {
        failures.push(format!("root probe failed: {error}"));
    }
    if let Err(error) = teardown {
        failures.push(format!("teardown failed: {error}"));
    }
    if let Err(error) = close {
        failures.push(format!("ephemeral key cleanup failed: {error}"));
    }
    failures.join("; ")
}

/// Runs the ephemeral scenario end to end.
fn run_ephemeral_scenario(live: &LiveContext) -> Result<EphemeralOutcome, LiveStepError> {
    let runtime = RUNTIME
        .as_ref()
        .map_err(|err| LiveStepError::Run(format!("tokio runtime should start: {err}")))?;
    runtime.block_on(run_ephemeral_async(live))
}

/// Asynchronous body of the ephemeral live scenario.
async fn run_ephemeral_async(live: &LiveContext) -> Result<EphemeralOutcome, LiveStepError> {
    let mut request = live
        .backend
        .default_request()
        .map_err(|err| LiveStepError::Run(format!("instance request failed: {err}")))?;
    // The scenario checks SSH access only; a cache volume and ambient cloud-init
    // would add unrelated failure modes.
    request.volume_id = None;
    request.cloud_init_user_data = None;
    let source =
        Utf8PathBuf::from_path_buf(live.source_dir.path().to_path_buf()).map_err(|path| {
            LiveStepError::Run(format!("source path is not UTF-8: {}", path.display()))
        })?;

    let PreparedScenario {
        prepared,
        ubuntu_syncer,
        root_syncer,
        key_path,
    } = prepare_scenario(live, &source)?;
    if let Err(error) = prepared.apply_run_user_data(&mut request) {
        return Err(close_with_error(
            prepared,
            LiveStepError::Run(format!("user-data composition failed: {error}")),
        ));
    }

    let orchestrator: RunOrchestrator<ScalewayBackend, ProcessCommandRunner> =
        RunOrchestrator::new(live.backend.clone(), ubuntu_syncer);
    let phases = orchestrator
        .execute_phases(&request, &source, "whoami")
        .await;
    let (handle, ledger, observed) = match phases {
        Ok(value) => value,
        Err(error) => return Err(close_with_error(prepared, map_run_error(&error))),
    };

    let root_result = match live.backend.wait_for_ready(&handle).await {
        Ok(networking) => root_syncer
            .run_remote_raw(&networking, "whoami")
            .map_err(|error| error.to_string()),
        Err(error) => Err(format!(
            "could not re-read instance networking for the root probe: {error}"
        )),
    };
    let teardown_result = orchestrator
        .teardown_observed(handle, &ledger)
        .await
        .map_err(|error| error.to_string());
    let close_result = prepared.close();
    let key_directory_removed = key_path.parent().is_some_and(|parent| !parent.exists());

    match (root_result, teardown_result, close_result) {
        (Ok(root), Ok(()), Ok(())) => Ok(EphemeralOutcome {
            ubuntu: observed.output,
            root,
            key_directory_removed,
        }),
        (root, teardown, close) => Err(LiveStepError::Run(render_failures(
            &root, &teardown, &close,
        ))),
    }
}

/// Asserts one `whoami` output is successful and names `expected`.
fn assert_whoami(output: &RemoteCommandOutput, expected: &str) -> Result<(), LiveStepError> {
    if output.exit_code != Some(0) {
        return Err(LiveStepError::Run(format!(
            "whoami as {expected} exited {:?}; stderr: {}",
            output.exit_code, output.stderr
        )));
    }
    if output.stdout.trim() != expected {
        return Err(LiveStepError::Run(format!(
            "whoami as {expected} reported {:?}",
            output.stdout.trim()
        )));
    }
    Ok(())
}

#[given("valid Scaleway credentials and an ephemeral SSH access configuration")]
fn valid_live_context(live_context: Gated<LiveContext>) { let _ = live_context.ready_or_skip(); }

#[when("I provision an ephemeral-key instance and run whoami as ubuntu then root")]
fn provision_ephemeral_and_probe(
    live_context: Gated<LiveContext>,
) -> Result<EphemeralOutcome, LiveStepError> {
    let live = live_context.ready_or_skip();
    match run_ephemeral_scenario(&live) {
        Ok(outcome) => Ok(outcome),
        Err(LiveStepError::PermissionsDenied(message)) => skip!("{}", message),
        Err(error) => Err(error),
    }
}

#[then("the ubuntu whoami reports ubuntu")]
fn ubuntu_whoami_reports_ubuntu(outcome: &EphemeralOutcome) -> Result<(), LiveStepError> {
    assert_whoami(&outcome.ubuntu, "ubuntu")
}

#[then("the root whoami reports root")]
fn root_whoami_reports_root(outcome: &EphemeralOutcome) -> Result<(), LiveStepError> {
    assert_whoami(&outcome.root, "root")
}

#[then("the ephemeral key directory is removed after teardown")]
fn key_directory_removed(outcome: &EphemeralOutcome) -> Result<(), LiveStepError> {
    if outcome.key_directory_removed {
        Ok(())
    } else {
        Err(LiveStepError::Run(String::from(
            "the ephemeral key directory survived teardown",
        )))
    }
}

#[scenario(
    path = "tests/features/scaleway_ssh_access.feature",
    name = "Ephemeral key authenticates ubuntu and root and is removed after teardown"
)]
fn scenario_ephemeral_ssh_access(_live_context: Gated<LiveContext>) {
    // The step definitions perform the scenario's work. The fixture parameter
    // registers `live_context` so the steps can inject it.
}
