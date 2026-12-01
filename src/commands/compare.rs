//! The `mriya compare` command.

use std::{io, sync::Arc};

use camino::Utf8PathBuf;
use mriya::{
    ManifestMode,
    PairedArm,
    PairedRequest,
    RequestRecord,
    RunManifest,
    RunOrchestrator,
    RunRecorder,
    RunStatus,
    StderrReporter,
    Syncer,
    provenance::stage_working_tree,
    sync::DeadlineCommandRunner,
};

use super::{build_backend_and_request, build_syncer, run_gate, write_manifest};
use crate::{
    CliError,
    cli::CompareCommand,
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
pub(crate) async fn exec_compare(command: CompareCommand) -> Result<i32, CliError> {
    compare_command(command).await
}

/// Stages both arms, runs the alternating schedule on one instance, and writes
/// the comparison manifest.
pub(crate) async fn compare_command(args: CompareCommand) -> Result<i32, CliError> {
    let (backend, request) = build_backend_and_request(&args.overrides)?;
    let syncer = build_syncer(&request)?;
    validate_command_args(&args.command)?;
    let pairs = validate_compare_pairs(args.pairs)?;
    let arm_specs = parse_compare_arms(&args.refs, &args.sources)?;
    let repository = Utf8PathBuf::from(&args.repo);
    let remote_command = render_remote_command(&args.command);

    let run_id = request
        .run_id
        .clone()
        .unwrap_or_else(mriya::provenance::run_id);
    let mut manifest = RunManifest::new(
        run_id,
        ManifestMode::Compare,
        RequestRecord::from_request(&request),
    );
    // The manifest exists before staging so an invalid ref or missing source
    // still leaves a record of the failure it caused.
    let staged = match stage_compare_arms(&arm_specs, &syncer, &repository, &mut manifest) {
        Ok(staged) => staged,
        Err(err) => {
            manifest.set_outcome(RunStatus::Failed, Some(1), Some(err.to_string()));
            return match write_manifest(&args.manifest, &manifest) {
                Ok(()) => Err(err),
                Err(manifest_err) => Err(CliError::Manifest(format!(
                    "{err}; additionally, the manifest could not be written: {manifest_err}"
                ))),
            };
        }
    };

    RunRecorder::new(&mut manifest, args.command.clone()).record_request(&request, syncer.config());
    let orchestrator = RunOrchestrator::new(backend, syncer)
        .with_reporter(Arc::new(StderrReporter::new(io::stderr())))
        .with_gate(run_gate(&request));
    let result = {
        let mut recorder = RunRecorder::new(&mut manifest, args.command.clone());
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
    let written = write_manifest(&args.manifest, &manifest);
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
fn stage_compare_arms(
    arms: &[CompareArmSpec],
    syncer: &Syncer<DeadlineCommandRunner>,
    repository: &camino::Utf8Path,
    manifest: &mut RunManifest,
) -> Result<Vec<PairedArm>, CliError> {
    let mut staged = Vec::with_capacity(arms.len());
    for arm in arms {
        let source = match &arm.source {
            CompareArmSource::Ref(reference) => {
                mriya::provenance::stage_ref(repository, reference, syncer.runner())
                    .map_err(|err| CliError::Provenance(err.to_string()))?
            }
            CompareArmSource::WorkingTree(path) => stage_working_tree(path, syncer)
                .map_err(|err| CliError::Provenance(err.to_string()))?,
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
