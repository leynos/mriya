//! Manifest creation, recording and failure reporting shared by the commands.
//!
//! The manifest exists before any fallible setup runs, so an unreadable
//! configuration, a rejected lifetime or a sync failure still leaves a failure
//! record when the caller asked for one. The original CLI diagnostic is
//! returned unchanged; only the recorded message is reduced to a safe category.

use mriya::{
    Backend as _,
    InstanceRequest,
    ManifestMode,
    ManifestWriter,
    RequestRecord,
    RunManifest,
    RunRecorder,
    RunStatus,
    ScalewayBackend,
    Syncer,
    provenance::{Clock, OutcomeRecord, RunIdSource},
    sync::DeadlineCommandRunner,
};

use crate::CliError;

/// The manifest-safe description of a staging failure.
///
/// A staging error can quote command output, which the manifest never stores.
/// The full diagnostic belongs in the CLI error instead.
pub(crate) const STAGING_FAILED_MESSAGE: &str = "source staging failed";

/// Starts the partial manifest a recorded command writes if setup fails.
///
/// The manifest exists before any fallible setup runs, so an unreadable
/// configuration or a rejected lifetime still leaves a failure record. Its
/// request section stays absent until the request has actually been built.
pub(crate) fn start_manifest(
    mode: ManifestMode,
    clock: &dyn Clock,
    run_ids: &dyn RunIdSource,
) -> RunManifest {
    RunManifest::new_partial(run_ids.next_run_id(), mode, clock.now_rfc3339())
}

/// Records the built request in a manifest before the syncer exists.
///
/// The cache and cloud-init sections need the sync configuration, so they are
/// filled in by [`record_manifest_cache`] once the syncer has been built.
pub(crate) fn record_manifest_request(
    manifest: &mut RunManifest,
    request: &InstanceRequest,
    backend: &ScalewayBackend,
) {
    if let Some(run_id) = request.canonical_run_id() {
        manifest.run_id = run_id;
    }
    manifest.set_request(RequestRecord::from_request(request, |kind| {
        backend.volume_type_name(kind)
    }));
}

/// The request, backend, syncer and command a cache record reads from.
pub(crate) struct CacheInputs<'a> {
    /// The request that will create the instance.
    pub(crate) request: &'a InstanceRequest,
    /// The backend adapter supplying provider volume names.
    pub(crate) backend: &'a ScalewayBackend,
    /// The syncer supplying the cache settings.
    pub(crate) syncer: &'a Syncer<DeadlineCommandRunner>,
    /// The command the manifest records.
    pub(crate) command: &'a [String],
}

/// Records the cache and cloud-init sections from a built syncer.
pub(crate) fn record_manifest_cache(manifest: &mut RunManifest, inputs: &CacheInputs<'_>) {
    let cache = inputs
        .syncer
        .config()
        .cache_settings(inputs.request.volume_id.clone());
    RunRecorder::new(manifest, inputs.command.to_vec()).record_request(
        inputs.request,
        &cache,
        |kind| inputs.backend.volume_type_name(kind),
    );
}

/// The partial manifest and destination an early failure is recorded into.
pub(crate) struct SetupRecord {
    /// Destination path, when the caller asked for a manifest.
    path: Option<String>,
    /// The manifest being built, when one was requested.
    manifest: Option<RunManifest>,
}

impl SetupRecord {
    /// Starts a partial manifest when `path` names a destination.
    pub(crate) fn start(
        path: Option<String>,
        mode: ManifestMode,
        clock: &dyn Clock,
        run_ids: &dyn RunIdSource,
    ) -> Self {
        let manifest = path
            .as_deref()
            .map(|_| start_manifest(mode, clock, run_ids));
        Self { path, manifest }
    }

    /// Returns the manifest, when one was requested.
    pub(crate) const fn manifest_mut(&mut self) -> Option<&mut RunManifest> {
        self.manifest.as_mut()
    }

    /// Records `err` as a setup failure and returns it for reporting.
    pub(crate) fn fail(&mut self, err: CliError, clock: &dyn Clock) -> CliError {
        record_setup_failure(self.path.as_deref(), &mut self.manifest, err, clock)
    }

    /// Records a validated-command failure and returns it for reporting.
    pub(crate) fn fail_cli(&mut self, err: CliError, clock: &dyn Clock) -> CliError {
        match (self.path.as_deref(), self.manifest.as_mut()) {
            (Some(destination), Some(active)) => {
                record_cli_failure(active, &err, clock);
                write_and_report(destination, active, err)
            }
            _ => err,
        }
    }

    /// Consumes the record, yielding the destination path and manifest.
    pub(crate) fn into_parts(self) -> (Option<String>, Option<RunManifest>) {
        (self.path, self.manifest)
    }
}

/// Returns the manifest-safe text for an early setup failure.
///
/// A configuration, backend or sync error can quote configuration values or
/// paths, so the manifest records only the failure category. A rejected
/// command-line override or command argument is already a fixed diagnostic and
/// is kept.
pub(crate) fn setup_failure_message(err: &CliError) -> String {
    match err {
        CliError::InvalidOverride { field, message } => {
            format!("invalid override for {field}: {message}")
        }
        CliError::InvalidCommand(_) => err.to_string(),
        CliError::InvalidCloudInit(_) => String::from("invalid cloud-init configuration"),
        CliError::Config(_) => String::from("configuration error"),
        CliError::Backend(_) => String::from("backend error"),
        CliError::Sync(_) => String::from("sync error"),
        _ => String::from("setup failed"),
    }
}

/// Records a failure that happened before an instance was requested.
pub(crate) fn record_cli_failure(manifest: &mut RunManifest, err: &CliError, clock: &dyn Clock) {
    manifest.set_outcome_at(
        OutcomeRecord::new(RunStatus::Failed, None, Some(err.to_string())),
        clock.now_rfc3339(),
    );
}

/// Writes the manifest and returns whichever failure must be reported.
pub(crate) fn write_and_report(path: &str, manifest: &RunManifest, err: CliError) -> CliError {
    match write_manifest(path, manifest) {
        Ok(()) => err,
        Err(manifest_err) => CliError::Manifest(format!(
            "{err}; additionally, the manifest could not be written: {manifest_err}"
        )),
    }
}

/// Records an early setup failure and returns the error to report.
///
/// The original CLI diagnostic is returned unchanged; only the manifest's
/// outcome message is reduced. A manifest-write failure is reported alongside
/// it, exactly as for a later failure.
pub(crate) fn finish_setup_failure(
    path: &str,
    manifest: &mut RunManifest,
    err: CliError,
    clock: &dyn Clock,
) -> CliError {
    manifest.set_outcome_at(
        OutcomeRecord::new(RunStatus::Failed, None, Some(setup_failure_message(&err))),
        clock.now_rfc3339(),
    );
    write_and_report(path, manifest, err)
}

/// Records an early setup failure when a manifest was requested.
pub(crate) fn record_setup_failure(
    path: Option<&str>,
    manifest: &mut Option<RunManifest>,
    err: CliError,
    clock: &dyn Clock,
) -> CliError {
    match (path, manifest.as_mut()) {
        (Some(destination), Some(active)) => finish_setup_failure(destination, active, err, clock),
        _ => err,
    }
}

/// Writes a manifest, mapping the failure onto the CLI's error surface.
pub(crate) fn write_manifest(path: &str, manifest: &RunManifest) -> Result<(), CliError> {
    ManifestWriter::new(path)
        .write(manifest)
        .map_err(|err| CliError::Manifest(err.to_string()))
}

/// Returns the manifest status a staging failure records.
///
/// A copy or extraction stopped by the attempt's declared lifetime is an
/// expiry, not a failure, so it is recorded the same way a workload stopped
/// for the same reason is.
pub(crate) const fn staging_status(error: &mriya::provenance::ProvenanceError) -> RunStatus {
    if error.is_expired() {
        RunStatus::Expired
    } else {
        RunStatus::Failed
    }
}

/// Records a staging failure and returns the error to report.
///
/// Reading the status from the staging error keeps the manifest outcome and
/// the returned error in agreement.
pub(crate) fn finish_staging_failure(
    path: &str,
    manifest: &mut RunManifest,
    err: &mriya::provenance::ProvenanceError,
    clock: &dyn Clock,
) -> CliError {
    manifest.set_outcome_at(
        OutcomeRecord::new(
            staging_status(err),
            None,
            Some(String::from(STAGING_FAILED_MESSAGE)),
        ),
        clock.now_rfc3339(),
    );
    let cli_err = CliError::Provenance(err.to_string());
    write_and_report(path, manifest, cli_err)
}
