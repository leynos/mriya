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
    let staged = stage_compare_arms(&arm_specs, &syncer, &repository)?;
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
    manifest.sources = staged
        .iter()
        .map(|arm| arm.source.identity().clone())
        .collect();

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
) -> Result<Vec<PairedArm>, CliError> {
    arms.iter()
        .map(|arm| {
            let source = match &arm.source {
                CompareArmSource::Ref(reference) => {
                    mriya::provenance::stage_ref(repository, reference, syncer.runner())
                        .map_err(|err| CliError::Provenance(err.to_string()))?
                }
                CompareArmSource::WorkingTree(path) => stage_working_tree(path, syncer)
                    .map_err(|err| CliError::Provenance(err.to_string()))?,
            };
            Ok(PairedArm {
                name: arm.name.clone(),
                source,
            })
        })
        .collect()
}
