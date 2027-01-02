//! BDD step definitions for artefact collection ordering and failure isolation.
//!
//! The scripted runner answers calls in FIFO order. A digest-directory setup
//! failure is deliberately queued in most scenarios: it skips the digest step
//! for every path (so no listing fetch is attempted) and the workspace
//! boundary check still runs before the transfer and cleanup, which keeps the
//! scenarios deterministic without a real guest filesystem.

use std::sync::Arc;

use camino::Utf8PathBuf;
use mriya::{
    collect::{CollectPath, CollectStatus, CollectionRequest},
    sync::SyncError,
};
use rstest_bdd_macros::{given, then};
use tempfile::TempDir;

use super::{
    bdd_steps::{StepError, context},
    test_helpers::{RunContext, RunContextResult, RunFailureKind, RunResult},
};

/// Builds a collection request over a fresh temporary destination.
fn collection_request(paths: &[&str]) -> Result<(CollectionRequest, Arc<TempDir>), StepError> {
    let temp = TempDir::new().map_err(|err| StepError::Assertion(err.to_string()))?;
    let destination = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .map_err(|path| StepError::Assertion(format!("non-UTF-8 path: {}", path.display())))?
        .join("artefacts");
    let parsed = paths
        .iter()
        .map(|raw| CollectPath::parse(raw))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let request = CollectionRequest::new(parsed, &destination)
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    Ok((request, Arc::new(temp)))
}

/// Configures artefact collection on `run_context`.
fn configure_collection(run_context: &mut RunContext, paths: &[&str]) -> Result<(), StepError> {
    let (request, temp) = collection_request(paths)?;
    run_context.collection = Some(request);
    run_context.collection_tmp = Some(temp);
    Ok(())
}

#[given("artefact collection is configured for \"{path}\"")]
fn collection_configured(
    run_context_result: RunContextResult,
    path: String,
) -> Result<RunContextResult, StepError> {
    let mut run_context = run_context_result?;
    configure_collection(&mut run_context, &[path.as_str()])?;
    Ok(Ok(run_context))
}

#[given("artefact collection is configured with no paths")]
fn collection_configured_without_paths(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let mut run_context = run_context_result?;
    configure_collection(&mut run_context, &[])?;
    Ok(Ok(run_context))
}

#[given("the collection digest setup fails")]
fn collection_digest_setup_fails(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context
        .runner
        .push_output(Some(1), "", "setup: cannot create digest directory\n");
    Ok(Ok(run_context))
}

#[given("the collection transfer succeeds")]
fn collection_transfer_succeeds(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    // One response for the workspace boundary check, one for the transfer and
    // one for the guest digest-directory cleanup that always runs after the
    // paths are processed.
    run_context.runner.push_success();
    run_context.runner.push_success();
    run_context.runner.push_success();
    Ok(Ok(run_context))
}

#[given("the collection transfer fails with status \"{code}\"")]
fn collection_transfer_fails(
    run_context_result: RunContextResult,
    code: i32,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    // The boundary check passes, the default collection policy retries a
    // failed transfer three times, then the cleanup command runs once.
    run_context.runner.push_success();
    for _ in 0..3 {
        run_context.runner.push_failure(code);
    }
    run_context.runner.push_success();
    Ok(Ok(run_context))
}

#[given("the remote command cannot be started")]
fn remote_command_cannot_start(
    run_context_result: RunContextResult,
) -> Result<RunContextResult, StepError> {
    let run_context = run_context_result?;
    run_context.runner.push_error(SyncError::Spawn {
        program: run_context.sync_config.ssh_bin.clone(),
        message: String::from("simulated workload spawn failure"),
    });
    Ok(Ok(run_context))
}

/// Reads the single collection report a scenario produced.
fn single_report(run_context: &RunContext) -> Result<mriya::collect::CollectionReport, StepError> {
    let snapshot = run_context
        .collection_reports
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let mut reports = snapshot.into_iter();
    match (reports.next(), reports.next()) {
        (Some(report), None) => Ok(report),
        (None, _) => Err(StepError::Assertion(String::from(
            "expected one collection report, got none",
        ))),
        (Some(_), Some(_)) => Err(StepError::Assertion(String::from(
            "expected one collection report, got more than one",
        ))),
    }
}

#[then("collection ran before the instance was destroyed")]
fn collection_ran_before_destroy(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let events = run_context.backend.events();
    let collect_at = events.iter().position(|event| *event == "collect");
    let destroy_at = events.iter().position(|event| *event == "destroy");
    if let (Some(collected), Some(destroyed)) = (collect_at, destroy_at)
        && collected < destroyed
    {
        return Ok(());
    }
    Err(StepError::Assertion(format!(
        "expected collect before destroy; events: {events:?}"
    )))
}

#[then("the collection report records \"{path}\" as \"{status}\"")]
fn collection_report_records(
    run_context_result: &RunContextResult,
    path: String,
    status: String,
) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let expected = match status.as_str() {
        "collected" => CollectStatus::Collected,
        "failed" => CollectStatus::Failed,
        "unverified" => CollectStatus::Unverified,
        other => {
            return Err(StepError::Assertion(format!(
                "unknown collection status `{other}`"
            )));
        }
    };
    let report = single_report(run_context)?;
    let recorded = report
        .paths
        .iter()
        .find(|entry| entry.path == path)
        .ok_or_else(|| {
            StepError::Assertion(format!(
                "expected a report entry for `{path}`; report: {report:?}"
            ))
        })?;
    if recorded.status == expected {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected `{path}` to be {expected:?}, got {:?}: {recorded:?}",
            recorded.status
        )))
    }
}

#[then("the collection report has no paths")]
fn collection_report_has_no_paths(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let report = single_report(run_context)?;
    if report.paths.is_empty() {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected no collection paths, got {:?}",
            report.paths
        )))
    }
}

#[then("collection did not run")]
fn collection_did_not_run(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let reports = run_context
        .collection_reports
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len();
    let events = run_context.backend.events();
    if reports == 0 && !events.contains(&"collect") {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "collection must not run; reports: {reports}, events: {events:?}"
        )))
    }
}

#[then("the run error is a remote failure")]
fn run_error_is_remote(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let Some(RunResult::Failure(failure)) = &run_context.outcome else {
        return Err(StepError::Assertion(String::from(
            "expected a remote failure, got a successful run",
        )));
    };
    if failure.kind == RunFailureKind::Remote {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected a remote failure, got {:?}: {}",
            failure.kind, failure.message
        )))
    }
}

#[then("the runner recorded only the readiness probe, workspace sync and remote command")]
fn only_expected_invocations(run_context_result: &RunContextResult) -> Result<(), StepError> {
    let run_context = context(run_context_result)?;
    let invocations = run_context.runner.invocations();
    let programs: Vec<&str> = invocations
        .iter()
        .map(|invocation| invocation.program.as_str())
        .collect();
    if programs == ["ssh", "rsync", "ssh"] {
        Ok(())
    } else {
        Err(StepError::Assertion(format!(
            "expected only the readiness probe, sync and remote command; got programs {programs:?}"
        )))
    }
}
