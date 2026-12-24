//! The `mriya compare` command.

use std::{io, sync::Arc};

use camino::Utf8PathBuf;
use mriya::{
    Backend as _,
    Cancellation,
    ManifestMode,
    PairedArm,
    PairedRequest,
    RequestRecord,
    RunGate,
    RunManifest,
    RunOrchestrator,
    RunRecorder,
    StderrReporter,
    Syncer,
    provenance::{Clock as _, RunIdSource as _, stage_working_tree},
};

use super::{
    STAGING_FAILED_MESSAGE,
    build_backend_and_request,
    build_syncer_with_deadline,
    install_signal_stop,
    resolve_command_deadline,
    resolve_request_deadline,
    staging_status,
    write_manifest,
};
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

/// Validates the command and arm set the comparison was asked to run.
///
/// Kept apart from [`compare_command`] so every pre-provisioning rejection is
/// funnelled through one failure record.
fn validated_arms(args: &CompareCommand) -> Result<(u32, Vec<CompareArmSpec>), CliError> {
    validate_command_args(&args.command)?;
    let pairs = validate_compare_pairs(args.pairs)?;
    let arms = parse_compare_arms(&args.refs, &args.sources)?;
    Ok((pairs, arms))
}

/// Records a pre-provisioning failure and returns the error to report.
///
/// The manifest is written before the error is returned, so a rejected
/// comparison leaves the failure record the plan promises.
fn finish_failed_manifest(
    path: &str,
    manifest: &mut RunManifest,
    err: CliError,
    clock: &dyn mriya::provenance::Clock,
) -> CliError {
    manifest.set_outcome_at(
        mriya::provenance::OutcomeRecord::new(
            mriya::provenance::RunStatus::Failed,
            None,
            Some(err.to_string()),
        ),
        clock.now_rfc3339(),
    );
    match write_manifest(path, manifest) {
        Ok(()) => err,
        Err(manifest_err) => CliError::Manifest(format!(
            "{err}; additionally, the manifest could not be written: {manifest_err}"
        )),
    }
}

/// Records a staging failure and returns the error to report.
///
/// Reading the status from the staging error keeps the manifest outcome and
/// the returned error in agreement.
fn finish_staging_failure(
    path: &str,
    manifest: &mut RunManifest,
    err: &mriya::provenance::ProvenanceError,
    clock: &dyn mriya::provenance::Clock,
) -> CliError {
    manifest.set_outcome_at(
        mriya::provenance::OutcomeRecord::new(
            staging_status(err),
            None,
            Some(String::from(STAGING_FAILED_MESSAGE)),
        ),
        clock.now_rfc3339(),
    );
    let cli_err = CliError::Provenance(err.to_string());
    match write_manifest(path, manifest) {
        Ok(()) => cli_err,
        Err(manifest_err) => CliError::Manifest(format!(
            "{cli_err}; additionally, the manifest could not be written: {manifest_err}"
        )),
    }
}

/// Stages both arms, runs the alternating schedule on one instance, and writes
/// the comparison manifest.
pub(crate) async fn compare_command(args: CompareCommand) -> Result<i32, CliError> {
    let clock = &mriya::provenance::SYSTEM_CLOCK;
    let run_ids = &mriya::provenance::SYSTEM_RUN_IDS;
    let (backend, request) = build_backend_and_request(&args.overrides)?;
    let request_deadline = resolve_request_deadline(&request, clock)?;
    let command_deadline = resolve_command_deadline(request_deadline, clock)?;
    let syncer = build_syncer_with_deadline(command_deadline)?;
    // The manifest exists before the command, arm set and source are
    // validated, so every one of those failures still leaves a record.
    let mut manifest = RunManifest::new_at(
        request
            .run_id
            .clone()
            .unwrap_or_else(|| run_ids.next_run_id()),
        ManifestMode::Compare,
        RequestRecord::from_request(&request, |kind| backend.volume_type_name(kind)),
        clock.now_rfc3339(),
    );
    let cache = syncer.config().cache_settings(request.volume_id.clone());
    RunRecorder::new(&mut manifest, args.command.clone()).record_request(
        &request,
        &cache,
        |kind| backend.volume_type_name(kind),
    );
    let (pairs, arm_specs) = validated_arms(&args)
        .map_err(|err| finish_failed_manifest(&args.manifest, &mut manifest, err, clock))?;
    let repository = Utf8PathBuf::from(&args.repo);
    let remote_command = render_remote_command(&args.command);
    let staged = stage_compare_arms(&arm_specs, &syncer, &repository, &mut manifest)
        .map_err(|err| finish_staging_failure(&args.manifest, &mut manifest, &err, clock))?;

    let cancellation = Cancellation::new();
    install_signal_stop(&cancellation);
    let gate = RunGate::new(syncer.command_deadline(), Some(cancellation));
    let orchestrator = RunOrchestrator::new(backend, syncer)
        .with_reporter(Arc::new(StderrReporter::new(io::stderr())))
        .with_gate(gate)
        .with_request_deadline(request_deadline);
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
mod tests {
    //! Staging facts and partial manifests for a comparison.

    use camino::Utf8PathBuf;
    use mriya::{
        RunManifest,
        provenance::{ManifestMode, RequestRecord},
        sync::{SyncConfig, Syncer},
        test_support::ScriptedRunner,
    };

    use super::stage_compare_arms;
    use crate::cli_args::{CompareArmSource, CompareArmSpec};

    /// Builds a syncer over a scripted runner.
    fn syncer(runner: ScriptedRunner) -> Syncer<ScriptedRunner> {
        let config = SyncConfig {
            rsync_bin: String::from("rsync"),
            ssh_bin: String::from("ssh"),
            ssh_user: String::from("ubuntu"),
            remote_path: String::from("/remote/path"),
            ssh_batch_mode: true,
            ssh_strict_host_key_checking: false,
            ssh_known_hosts_file: String::from("/dev/null"),
            ssh_identity_file: None,
            volume_mount_path: String::from("/mriya"),
            route_build_caches: false,
            create_cache_directories: false,
        };
        Syncer::new(config, runner).expect("the syncer should build")
    }

    fn manifest() -> RunManifest {
        let request = RequestRecord {
            image_label: String::from("ubuntu"),
            instance_type: String::from("DEV1-S"),
            zone: String::from("fr-par-1"),
            architecture: String::from("x86_64"),
            cache_volume_id: None,
            boot_volume_type: None,
            boot_volume_size_gb: None,
            cloud_init_requested: false,
            run_id: Some(String::from("run-1")),
            expires_at_unix_seconds: None,
        };
        RunManifest::new_at(
            "run-1",
            ManifestMode::Compare,
            request,
            String::from("2026-01-01T00:00:00Z"),
        )
    }

    /// Queues the nine runner calls one working-tree stage makes.
    fn queue_stage(runner: &ScriptedRunner) {
        for _ in 0..9 {
            runner.push_success();
        }
    }

    fn source(name: &str, path: &camino::Utf8Path) -> CompareArmSpec {
        CompareArmSpec {
            name: String::from(name),
            source: CompareArmSource::WorkingTree(path.to_path_buf()),
        }
    }

    #[test]
    fn every_staged_arm_is_recorded_with_its_name() {
        let first_dir = tempfile::TempDir::new().expect("the first tree");
        let second_dir = tempfile::TempDir::new().expect("the second tree");
        let first = Utf8PathBuf::from_path_buf(first_dir.path().to_path_buf()).expect("UTF-8");
        let second = Utf8PathBuf::from_path_buf(second_dir.path().to_path_buf()).expect("UTF-8");
        let runner = ScriptedRunner::new();
        queue_stage(&runner);
        queue_stage(&runner);
        let syncer = syncer(runner);
        let mut manifest = manifest();
        let arms = [source("baseline", &first), source("candidate", &second)];

        let staged = stage_compare_arms(&arms, &syncer, camino::Utf8Path::new("."), &mut manifest)
            .expect("both arms should stage");

        assert_eq!(staged.len(), 2);
        assert_eq!(manifest.sources.len(), 2);
        let names = manifest
            .sources
            .iter()
            .filter_map(|source| source.arm.as_deref())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["baseline", "candidate"]);
    }

    #[test]
    fn a_failed_second_arm_keeps_the_first_arm_facts() {
        let first_dir = tempfile::TempDir::new().expect("the first tree");
        let first = Utf8PathBuf::from_path_buf(first_dir.path().to_path_buf()).expect("UTF-8");
        let runner = ScriptedRunner::new();
        queue_stage(&runner);
        let syncer = syncer(runner);
        let mut manifest = manifest();
        let arms = [
            source("baseline", &first),
            source("candidate", camino::Utf8Path::new("/missing/candidate")),
        ];

        let err = stage_compare_arms(&arms, &syncer, camino::Utf8Path::new("."), &mut manifest)
            .expect_err("a missing source must fail staging");

        assert!(err.to_string().contains("candidate") || err.to_string().contains("missing"));
        assert_eq!(manifest.sources.len(), 1);
        assert_eq!(
            manifest.sources.first().and_then(|s| s.arm.as_deref()),
            Some("baseline")
        );
    }
}
