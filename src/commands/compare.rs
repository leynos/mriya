//! The `mriya compare` command.
//!
//! [`exec_compare`] is the composition root: it supplies the production seams
//! and hands the cancellation channel the binary installed its signal handlers
//! on to the comparison. [`prepare_compare`] builds the request, manifest and
//! bounded syncer without side effects beyond failure recording, and
//! [`dispatch_compare`] stages the arms and runs the paired schedule.

use std::sync::Arc;

use camino::Utf8PathBuf;
use mriya::{
    Cancellation,
    InstanceRequest,
    ManifestMode,
    PairedArm,
    PairedRequest,
    RunGate,
    RunManifest,
    RunOrchestrator,
    RunRecorder,
    ScalewayBackend,
    StderrReporter,
    Syncer,
    provenance::stage_working_tree,
    sync::DeadlineCommandRunner,
};

use super::{
    CacheInputs,
    CliSeams,
    RequestSeams,
    build_backend_and_request_with,
    build_syncer_from_config,
    finish_setup_failure,
    finish_staging_failure,
    record_manifest_cache,
    record_manifest_request,
    resolve_command_deadline,
    resolve_request_deadline,
    start_manifest,
    write_manifest,
};
use crate::{
    CliError,
    cli::{CompareCommand, RunOverrides},
    cli_args::{
        CompareArmSource,
        CompareArmSpec,
        parse_compare_arms,
        render_remote_command,
        validate_command_args,
        validate_compare_pairs,
    },
};

/// Runs the `compare` subcommand.
///
/// For example, two arms named `baseline` and `candidate` run in the order
/// A/B, B/A, A/B, B/A, A/B for five pairs on one instance.
pub(crate) async fn exec_compare(
    command: CompareCommand,
    cancellation: &Cancellation,
) -> Result<i32, CliError> {
    compare_command_with(command, &CliSeams::production(cancellation.clone())).await
}

/// Runs the comparison workflow with its external dependencies supplied.
///
/// The manifest exists before any fallible setup, so a configuration, backend,
/// lifetime or sync failure still leaves a failure record when the destination
/// is writable. Its request section stays absent until the request has been
/// built.
///
/// # Errors
///
/// Returns the first failure from request construction, arm validation,
/// staging, the schedule or teardown.
pub(crate) async fn compare_command_with(
    args: CompareCommand,
    seams: &CliSeams<'_>,
) -> Result<i32, CliError> {
    let prepared = prepare_compare(args, seams)?;
    dispatch_compare(prepared, seams).await
}

/// The backend, request, syncer and validated arms a comparison dispatches with.
pub(super) struct PreparedCompare {
    /// The backend adapter.
    backend: ScalewayBackend,
    /// The request that will create the instance.
    request: InstanceRequest,
    /// The syncer bounded by the declared lifetime.
    syncer: Syncer<DeadlineCommandRunner>,
    /// The request expiry resolved once before staging.
    request_deadline: Option<std::time::Instant>,
    /// Number of alternating pairs.
    pairs: u32,
    /// Validated arm specifications.
    arm_specs: Vec<CompareArmSpec>,
    /// Repository used to resolve `--ref` arms.
    repository: Utf8PathBuf,
    /// The rendered remote command.
    remote_command: String,
    /// Path the manifest is written to.
    manifest_path: String,
    /// The manifest to update.
    manifest: RunManifest,
    /// The command the manifest records.
    command: Vec<String>,
}

/// Validates the command and arm set the comparison was asked to run.
fn validated_arms(args: &CompareCommand) -> Result<(u32, Vec<CompareArmSpec>), CliError> {
    validate_command_args(&args.command)?;
    let pairs = validate_compare_pairs(args.pairs)?;
    let arms = parse_compare_arms(&args.refs, &args.sources)?;
    Ok((pairs, arms))
}

impl PreparedCompare {
    /// Returns the request and command deadlines the prepared comparison uses.
    #[cfg(test)]
    pub(super) const fn deadlines(
        &self,
    ) -> (Option<std::time::Instant>, Option<std::time::Instant>) {
        (self.request_deadline, self.syncer.command_deadline())
    }
}

/// Builds the request, manifest, bounded syncer and validated arms.
///
/// Every fallible setup step records a safe failure outcome in the manifest,
/// then returns the original CLI diagnostic.
pub(super) fn prepare_compare(
    args: CompareCommand,
    seams: &CliSeams<'_>,
) -> Result<PreparedCompare, CliError> {
    let mut manifest = start_manifest(ManifestMode::Compare, seams.clock, seams.run_ids);
    let (backend, request) =
        build_compare_request(&args.overrides, seams, &args.manifest, &mut manifest)?;
    let (request_deadline, command_deadline) =
        resolve_compare_deadlines(&request, seams, &args.manifest, &mut manifest)?;
    let sync_config = seams
        .config
        .sync()
        .map_err(|err| finish_setup_failure(&args.manifest, &mut manifest, err, seams.clock))?;
    let syncer = build_syncer_from_config(sync_config, command_deadline, seams.signals.scope())
        .map_err(|err| finish_setup_failure(&args.manifest, &mut manifest, err, seams.clock))?;
    record_manifest_cache(
        &mut manifest,
        &CacheInputs {
            request: &request,
            backend: &backend,
            syncer: &syncer,
            command: &args.command,
        },
    );
    let (pairs, arm_specs) = validated_arms(&args)
        .map_err(|err| finish_setup_failure(&args.manifest, &mut manifest, err, seams.clock))?;
    Ok(PreparedCompare {
        backend,
        request,
        syncer,
        request_deadline,
        pairs,
        arm_specs,
        repository: Utf8PathBuf::from(&args.repo),
        remote_command: render_remote_command(&args.command),
        manifest_path: args.manifest,
        manifest,
        command: args.command,
    })
}

/// Loads configuration and builds the backend and request for a comparison.
fn build_compare_request(
    overrides: &RunOverrides,
    seams: &CliSeams<'_>,
    manifest_path: &str,
    manifest: &mut RunManifest,
) -> Result<(ScalewayBackend, InstanceRequest), CliError> {
    let scaleway_config = seams
        .config
        .scaleway()
        .map_err(|err| finish_setup_failure(manifest_path, manifest, err, seams.clock))?;
    let (backend, request) = build_backend_and_request_with(
        &scaleway_config,
        overrides,
        &RequestSeams {
            env: seams.env.as_ref(),
            clock: seams.clock,
            run_ids: seams.run_ids,
        },
    )
    .map_err(|err| finish_setup_failure(manifest_path, manifest, err, seams.clock))?;
    record_manifest_request(manifest, &request, &backend);
    Ok((backend, request))
}

/// Resolves the request and command deadlines once for the comparison.
fn resolve_compare_deadlines(
    request: &InstanceRequest,
    seams: &CliSeams<'_>,
    manifest_path: &str,
    manifest: &mut RunManifest,
) -> Result<(Option<std::time::Instant>, std::time::Instant), CliError> {
    let request_deadline = resolve_request_deadline(request, seams.clock)
        .map_err(|err| finish_setup_failure(manifest_path, manifest, err, seams.clock))?;
    let command_deadline = resolve_command_deadline(request_deadline, seams.clock)
        .map_err(|err| finish_setup_failure(manifest_path, manifest, err, seams.clock))?;
    Ok((request_deadline, command_deadline))
}

/// Stages both arms, runs the alternating schedule and writes the manifest.
async fn dispatch_compare(
    prepared: PreparedCompare,
    seams: &CliSeams<'_>,
) -> Result<i32, CliError> {
    let PreparedCompare {
        backend,
        request,
        syncer,
        request_deadline,
        pairs,
        arm_specs,
        repository,
        remote_command,
        manifest_path,
        mut manifest,
        command,
    } = prepared;
    let staged = match stage_compare_arms(&arm_specs, &syncer, &repository, &mut manifest) {
        Ok(staged) => staged,
        Err(err) => {
            return Err(finish_staging_failure(
                &manifest_path,
                &mut manifest,
                &err,
                seams.clock,
            ));
        }
    };
    let gate = RunGate::new(syncer.command_deadline(), Some(seams.signals.clone()))
        .with_shared_monotonic_clock(Arc::clone(&seams.monotonic));
    let orchestrator = RunOrchestrator::new(backend, syncer)
        .with_reporter(Arc::new(StderrReporter::new(std::io::stderr())))
        .with_gate(gate)
        .with_request_deadline(request_deadline)
        .with_shared_env(Arc::clone(&seams.env))
        .with_clock(seams.clock);
    let result = {
        let mut recorder = RunRecorder::new(&mut manifest, command);
        orchestrator
            .execute_paired(
                &PairedRequest {
                    request: &request,
                    arms: &staged,
                    remote_command: &remote_command,
                    pairs,
                },
                &mut recorder,
            )
            .await
    };
    drop(staged);
    let written = write_manifest(&manifest_path, &manifest);
    match (result, written) {
        (Ok(outcome), Ok(())) => Ok(outcome.exit_code),
        (Err(err), Ok(())) => Err(err.into()),
        (Ok(_), Err(err)) => Err(err),
        (Err(run_err), Err(manifest_err)) => Err(CliError::Manifest(format!(
            "{run_err}; additionally, the manifest could not be written: {manifest_err}"
        ))),
    }
}

/// Stages every comparison arm in declaration order.
///
/// A working-tree arm is copied through the syncer; a ref arm is materialized
/// from the repository the CLI named. Staging both before provisioning means a
/// bad ref or missing source fails before an instance exists.
fn stage_compare_arms<R: mriya::sync::CommandRunner>(
    arms: &[CompareArmSpec],
    syncer: &Syncer<R>,
    repository: &camino::Utf8Path,
    manifest: &mut RunManifest,
) -> Result<Vec<PairedArm>, mriya::provenance::ProvenanceError> {
    let mut staged = Vec::with_capacity(arms.len());
    for arm in arms {
        let source = match &arm.source {
            CompareArmSource::Ref(reference) => {
                mriya::provenance::stage_ref(repository, reference, syncer.runner())?
            }
            CompareArmSource::WorkingTree(path) => stage_working_tree(path, syncer)?,
        };
        // Record each completed arm as it finishes, so a failure on the
        // second arm still leaves the first arm's facts in the manifest.
        let mut identity = source.identity().clone();
        identity.arm = Some(arm.name.clone());
        manifest.sources.push(identity);
        staged.push(PairedArm {
            name: arm.name.clone(),
            source,
        });
    }
    Ok(staged)
}

#[cfg(test)]
#[path = "compare_tests.rs"]
mod tests;
