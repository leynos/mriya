//! The `mriya init` command.
//!
//! This module implements the `mriya init` workflow: it composes the
//! provisioning backend and syncer, opens the journal-backed ownership ledger,
//! runs the initialized run, and reports the result to the operator. It relies
//! on `src/init/` for the request, errors and config-store helpers, while
//! keeping CLI wiring and output inside the command layer.

use std::{
    io::{self, Write as _},
    sync::Arc,
};

use camino::Utf8PathBuf;
use mriya::{
    AllocationScope,
    Cancellation,
    ConfigStore,
    InitConfig,
    InitOrchestrator,
    InitRequestInputs,
    ScalewayBackend,
    ScalewayConfig,
    StderrReporter,
    StreamingCommandRunner,
    SyncConfig,
    Syncer,
    request_from_loaded_config,
};

use super::{report_pending_journals, report_warnings};
use crate::{CliError, cli::InitCommand};

/// Runs the `init` subcommand.
///
/// For example, a successful init yields 0, while an invalid configuration
/// yields [`CliError::Config`] for the caller to report.
pub(crate) async fn exec_init(
    command: InitCommand,
    cancellation: &Cancellation,
) -> Result<i32, CliError> {
    init_command(command, cancellation).await
}

/// Creates a cache volume for the current project and records it in the
/// configuration, printing the volume ID and configuration path.
///
/// The project name is the working directory's final component, or `mriya`
/// when there is none.
///
/// For example, running in `/home/ada/work` creates a cache volume named
/// `work` and reports success, while a provider rejection becomes the
/// corresponding [`CliError`].
pub(crate) async fn init_command(
    args: InitCommand,
    cancellation: &Cancellation,
) -> Result<i32, CliError> {
    let scaleway_config =
        ScalewayConfig::load_without_cli_args().map_err(|err| CliError::Config(err.to_string()))?;
    let init_config =
        InitConfig::load_without_cli_args().map_err(|err| CliError::Config(err.to_string()))?;
    let sync_config =
        SyncConfig::load_without_cli_args().map_err(|err| CliError::Config(err.to_string()))?;

    let backend = ScalewayBackend::new(scaleway_config.clone())
        .map_err(|err| CliError::Backend(err.to_string()))?;
    // Interactive SSH may read the terminal for a passphrase, so a bounded
    // probe must stay in the foreground process group when batch mode is off.
    // Batch mode keeps full descendant cleanup under the deadline.
    let runner = if sync_config.ssh_batch_mode {
        StreamingCommandRunner::new(cancellation.scope())
    } else {
        StreamingCommandRunner::new(cancellation.scope()).without_process_group_isolation()
    };
    let syncer = Syncer::new(sync_config, runner).map_err(|err| CliError::Sync(err.to_string()))?;

    let cwd = std::env::current_dir().map_err(|err| CliError::Config(err.to_string()))?;
    let cwd_path = Utf8PathBuf::from_path_buf(cwd)
        .map_err(|path| CliError::Config(path.display().to_string()))?;
    let project_name = cwd_path.file_name().unwrap_or("mriya");

    // The environment overrides any file value on every run, so the request
    // records it separately; `init` refuses to replace it even with `--force`.
    let scan = ortho_config::process_scan_env_source();
    let request = request_from_loaded_config(
        InitRequestInputs {
            scaleway: &scaleway_config,
            init_config: &init_config,
            project_name,
            overwrite_existing_volume_id: args.force,
        },
        scan.as_ref(),
    )
    .map_err(|err| CliError::Config(err.to_string()))?;

    report_pending_journals(&mockable::DefaultEnv);
    let ledger = crate::cli_state::open_ledger(
        AllocationScope::new(
            request.volume.zone.clone(),
            request.volume.project_id.clone(),
        ),
        &mockable::DefaultEnv,
    )?;

    let orchestrator = InitOrchestrator::new(backend, syncer, ConfigStore::new())
        .with_reporter(Arc::new(StderrReporter::new(io::stderr())));
    let outcome = orchestrator
        .execute(&request, &ledger, cancellation)
        .await?;

    report_warnings(&outcome.warnings);
    writeln!(
        io::stdout(),
        "created cache volume {} and updated {}",
        outcome.volume_id,
        outcome.config_path.as_str()
    )
    .ok();

    Ok(0)
}
